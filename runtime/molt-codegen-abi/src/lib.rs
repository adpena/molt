#![no_std]

#[cfg(all(feature = "free-threaded", target_arch = "wasm32"))]
compile_error!(
    "Molt free-threaded mode is not supported on wasm32 yet: declare and prove a shared-memory + atomics host capability before enabling it"
);

#[cfg(all(
    feature = "free-threaded",
    not(target_arch = "wasm32"),
    not(target_has_atomic = "32")
))]
compile_error!("Molt native free-threaded mode requires 32-bit atomic operations");

#[cfg(test)]
extern crate std;

mod heap_kinds_generated;
pub use heap_kinds_generated::*;

mod attached_context_generated;
pub use attached_context_generated::*;

/// Typed runtime callable identity (HF-881).
mod runtime_callables_generated;
pub use runtime_callables_generated::*;

pub mod boxed_word;
pub mod builtin_field;
pub mod c_width;
pub mod closure_slot;
pub mod code_location;
pub mod exception_layout;
pub mod field_slot;
pub mod frame_record;
pub mod global_slot;
pub mod inline_refcount;
pub mod iter_step;
pub mod list_item;
pub mod literal_cell;
pub mod method_site;
pub mod module_ready;
pub mod module_registry;
pub mod object_lifecycle;
pub mod proof_witness;
pub mod static_cell;
pub mod task_site;
pub mod tee_step;
#[cfg(test)]
mod test_machine;
pub mod thread_record;
pub mod word;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperatingSystem {
    Windows,
    Macos,
    Linux,
    Wasm,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Architecture {
    X86_64,
    Aarch64,
    Wasm32,
    Wasm64,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Endianness {
    Little,
    Big,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PointerWidth {
    Bits32,
    Bits64,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostPlatform {
    pub os: OperatingSystem,
    pub arch: Architecture,
    pub pointer_width: PointerWidth,
    pub endianness: Endianness,
}

impl HostPlatform {
    pub const fn current() -> Self {
        Self {
            os: current_os(),
            arch: current_arch(),
            pointer_width: current_pointer_width(),
            endianness: current_endianness(),
        }
    }

    pub const fn supports_nanbox_word_abi(self) -> bool {
        matches!(self.pointer_width, PointerWidth::Bits64)
    }
}

pub const HOST_PLATFORM: HostPlatform = HostPlatform::current();

pub const POINTER_PAYLOAD_BITS: u32 = 48;
pub const INLINE_INT_PAYLOAD_BITS: u32 = 47;
pub const TAG_FIELD_SHIFT: i64 = 48;
pub const SPECIAL_TAG_BASE: i64 = 0x7ff9;
pub const SPECIAL_TAG_LIMIT: i64 = 5;

pub const QNAN: u64 = 0x7ff8_0000_0000_0000;
pub const TAG_INT: u64 = 0x0001_0000_0000_0000;
pub const TAG_BOOL: u64 = 0x0002_0000_0000_0000;
pub const TAG_NONE: u64 = 0x0003_0000_0000_0000;
pub const TAG_PTR: u64 = 0x0004_0000_0000_0000;
pub const TAG_PENDING: u64 = 0x0005_0000_0000_0000;
pub const TAG_MASK: u64 = 0x0007_0000_0000_0000;
pub const POINTER_MASK: u64 = (1u64 << POINTER_PAYLOAD_BITS) - 1;

pub const INT_WIDTH: u64 = INLINE_INT_PAYLOAD_BITS as u64;
pub const INT_MASK: u64 = (1u64 << INT_WIDTH) - 1;
pub const INT_SIGN_BIT: u64 = 1u64 << (INT_WIDTH - 1);
pub const INT_SHIFT: i64 = (64 - INT_WIDTH) as i64;
pub const INT_MIN_INLINE: i64 = -(1_i64 << (INT_WIDTH - 1));
pub const INT_MAX_INLINE: i64 = (1_i64 << (INT_WIDTH - 1)) - 1;
pub const INLINE_INT_BIAS: i64 = 1_i64 << (INT_WIDTH - 1);
pub const INLINE_INT_LIMIT: i64 = 1_i64 << INT_WIDTH;

pub const QNAN_TAG_MASK_I64: i64 = (QNAN | TAG_MASK) as i64;
pub const QNAN_TAG_INT_I64: i64 = (QNAN | TAG_INT) as i64;
pub const QNAN_TAG_BOOL_I64: i64 = (QNAN | TAG_BOOL) as i64;
pub const QNAN_TAG_NONE_I64: i64 = (QNAN | TAG_NONE) as i64;
pub const QNAN_TAG_PTR_I64: i64 = (QNAN | TAG_PTR) as i64;
pub const QNAN_TAG_PENDING_I64: i64 = (QNAN | TAG_PENDING) as i64;

/// The word in a module namespace slot whose name is unbound
/// (call_anatomy.md 4.5). It is never a Python value: the async pending word
/// carries payload 0, and every slot reader branches on this word before use.
pub const NAMESPACE_SLOT_UNBOUND: u64 = QNAN | TAG_PENDING | 1;

// List storage field offsets, from the object's storage pointer: the data
// pointer, the length and the capacity of `MoltVec`
// (runtime/molt-runtime-core/src/molt_vec.rs, which asserts them at compile
// time), the one storage of every list kind. Each is a 64-bit word on every
// target.
pub const LIST_STORAGE_DATA_OFFSET: i32 = 0;
pub const LIST_STORAGE_LEN_OFFSET: i32 = 8;
pub const LIST_STORAGE_CAP_OFFSET: i32 = 16;
// The tracked owner's mutation generation and heap-edge count sit immediately
// before its `MoltVec`, as 64-bit words on every target (molt-runtime
// `object/backing.rs` `TrackedVecBox`, which asserts both): a list append
// advances both from the storage pointer.
pub const LIST_STORAGE_MUTATION_EPOCH_OFFSET: i32 = -16;
pub const LIST_STORAGE_HEAP_EDGES_OFFSET: i32 = -8;

/// The function object's executable call target, from its payload pointer.
/// Slot 0 is the callable's identity, which is a key, not an address, for a
/// runtime callable; compiled code that calls a function object directly
/// calls this word (runtime/molt-runtime/src/object/layout.rs owns the slots).
pub const FUNCTION_CALL_TARGET_OFFSET: i32 = 64;

// Tuple storage offsets, from the object's data pointer: a tuple keeps its
// length word and then its items inline (`TupleStorage` in
// runtime/molt-runtime/src/object/layout.rs, which asserts them at compile time).
pub const TUPLE_STORAGE_LEN_OFFSET: i32 = 0;
pub const TUPLE_STORAGE_ITEMS_OFFSET: i32 = 8;

pub const GENERATOR_CONTROL_BYTES: i32 = 48;
// A generator's control region, the first `GENERATOR_CONTROL_BYTES` of its
// payload. Edge slots own a boxed value that heap traversal visits and
// detachment takes; raw words hold plain integers and are never edges.
/// Edge: the value `send()` passes to the resumed body.
pub const GEN_SEND_OFFSET: usize = 0;
/// Edge: the exception `throw()` injects at the resumed yield.
pub const GEN_THROW_OFFSET: usize = 8;
/// Raw word: the activation's frame state (`async_rt::generators::FrameState`).
pub const GEN_STATE_OFFSET: usize = 16;
/// Edge: the generator's `__name__`, a str (CPython's `gi_name`).
pub const GEN_NAME_OFFSET: usize = 24;
/// Edge: the iterator a `yield from` delegates to.
pub const GEN_YIELD_FROM_OFFSET: usize = 32;
/// Edge: the generator's `__qualname__`, a str (CPython's `gi_qualname`).
pub const GEN_QUALNAME_OFFSET: usize = 40;
/// Every control-region slot that owns a reference, the one layout authority
/// for heap traversal and detachment. The activation's saved exception state
/// lives in its sidecar.
pub const GEN_EDGE_OFFSETS: [usize; 5] = [
    GEN_SEND_OFFSET,
    GEN_THROW_OFFSET,
    GEN_NAME_OFFSET,
    GEN_YIELD_FROM_OFFSET,
    GEN_QUALNAME_OFFSET,
];

/// The resume label a generator body stores at its normal return. The poll
/// returns the yielded or returned value itself, with no `(value, done)`
/// tuple, and this label tells the runtime that the body completed, as a Rust
/// coroutine's `Returned` discriminant does. No resume label is `i64::MIN`:
/// native labels are small and non-negative, and WASM stores `!index` of a
/// dispatch target. The runtime turns the report into its frame state at once.
pub const GENERATOR_RESUME_RETURNED: i64 = i64::MIN;
pub const TASK_KIND_FUTURE: i64 = 0;
pub const TASK_KIND_GENERATOR: i64 = 1;
pub const TASK_KIND_COROUTINE: i64 = 2;

pub const FUNC_DEFAULT_NONE: i64 = 1;
pub const FUNC_DEFAULT_DICT_POP: i64 = 2;
pub const FUNC_DEFAULT_DICT_UPDATE: i64 = 3;

// Binding homes of a synchronous Python frame: per code slot, in the code
// object's localsplus order, a storage kind word then its bits. The homes own
// the frame's bindings: a compiled store hands its operand's reference to the
// home, publishes the pair, then releases what the home held; a PEP 667 frame
// proxy writes the same pairs (molt-runtime builtins/frames/bindings.rs).
// The homes follow the frame record's header: the record's base is their base.
pub const FRAME_HOME_WORDS: usize = 2;
pub const FRAME_HOME_BYTES: i64 = 16;
pub const FRAME_HOME_KIND_OFFSET: i32 = 0;
pub const FRAME_HOME_BITS_OFFSET: i32 = 8;
/// Raw LocationId immediately before the lent home base, including zero-home frames.
pub const FRAME_LOCATION_OFFSET: i32 = -8;
/// The slot is unbound; the bits are zero.
pub const FRAME_HOME_UNBOUND: i64 = 0;
/// The bits are the binding, a boxed object the home owns one reference to.
pub const FRAME_HOME_PLAIN: i64 = 1;
/// The bits are the binding's raw i64 value; observers box it.
pub const FRAME_HOME_RAW_INT: i64 = 2;
/// The bits are the frame's cell of a variable closures capture (a cellvar or
/// a freevar), which the home owns a reference to; the binding is its
/// contents.
pub const FRAME_HOME_CELL: i64 = 3;
/// The bits are a cell the compiler keeps for a plain local, which the home
/// owns a reference to; the binding is its contents, with plain-local proxy
/// semantics.
pub const FRAME_HOME_PRIVATE_CELL: i64 = 5;
/// Set in exactly the kinds that own a reference to their bits.
pub const FRAME_HOME_HOLDS_REFERENCE: i64 = 1;

// The thread record: the per-thread execution facts compiled code reads and
// writes with plain loads and stores, as CPython's code reads its
// `PyThreadState`. `molt_thread_record` lends its address; compiled code takes
// it once per invocation. The layout is `ExecutionTls` in
// runtime/molt-runtime/src/state/tls.rs, which asserts every offset below.
/// One byte: an exception is pending in the active execution context.
pub const THREAD_RECORD_EXCEPTION_PENDING_OFFSET: i32 = 0;
/// u64: the callable an invoker hands to the next compiled frame entry
/// (a borrowed function or task object), or zero.
pub const THREAD_RECORD_PENDING_INVOCATION_OFFSET: i32 = 8;
/// u64: address of the attached runtime's aligned atomic u32 pending-work word.
/// Borrowed for the invocation under its runtime execution lease. Read once at
/// entry; async poll sites load the word atomically, never the pointer afresh.
pub const THREAD_RECORD_PENDING_WORK_PTR_OFFSET: i32 = 16;
pub const THREAD_RECORD_PENDING_WORK_WORD_BYTES: u32 = 4;
/// u64: the executing Python frame's record base (its homes base), or zero.
/// The chain it heads is the runtime's one frame authority
/// (molt-runtime builtins/frames/records.rs).
pub const THREAD_RECORD_FRAME_TOP_OFFSET: i32 = 24;
/// u64: the first free byte of the thread's current frame-arena chunk.
pub const THREAD_RECORD_ARENA_TOP_OFFSET: i32 = 32;
/// u64: the end of the thread's current frame-arena chunk.
pub const THREAD_RECORD_ARENA_LIMIT_OFFSET: i32 = 40;
/// u64: the `inline_refcount::CompiledRefcountAdmission` compiled code may use,
/// kept current by the runtime at every change of its inputs (GIL, lifecycle
/// lease, shutdown drain and C-extension depth). An invocation reads it once at
/// entry, as it used to call the runtime for it.
pub const THREAD_RECORD_REFCOUNT_ADMISSION_OFFSET: i32 = 48;
/// u64: 1 when the process collects runtime profile counters, else 0; published
/// with the runtime execution binding.
pub const THREAD_RECORD_PROFILE_ENABLED_OFFSET: i32 = 56;
/// u64: the Python frames this thread's execution stack counts against the
/// recursion limit (`thread_record::generate_recursion_admits`).
pub const THREAD_RECORD_RECURSION_DEPTH_OFFSET: i32 = 64;
/// u64: address of the attached runtime's u64 recursion limit, which
/// `sys.setrecursionlimit` stores with relaxed ordering; published with the
/// runtime execution binding, as the pending-work pointer is.
pub const THREAD_RECORD_RECURSION_LIMIT_PTR_OFFSET: i32 = 72;
/// u64: nonzero while a terminal release runs on the thread (the outermost
/// release's custody state, molt-runtime `object/bounded_release.rs`). A
/// compiled inline free requires zero (`object_lifecycle`).
pub const THREAD_RECORD_TERMINAL_RELEASE_OFFSET: i32 = 80;
/// u64: the bound runtime's builtin `object` class, boxed, or zero; published
/// with the runtime execution binding. Compiled `object()` allocates it.
pub const THREAD_RECORD_OBJECT_CLASS_OFFSET: i32 = 88;
/// u64: the bound runtime's GC record (`object_lifecycle::GC_RECORD_*`), or
/// zero; published with the runtime execution binding. Compiled code tracks and
/// untracks a plain instance through it.
pub const THREAD_RECORD_GC_RECORD_OFFSET: i32 = 96;
/// u64: address of the bound runtime's canonical missing-singleton slot (a
/// data pointer, null until created), or zero; published with the binding.
/// Compiled allocation fills a field with the missing word it names.
pub const THREAD_RECORD_MISSING_SLOT_OFFSET: i32 = 104;
/// u64: the current thread's handler depth. Resizing the handled-exception
/// stack is a separate operation with ownership effects.
pub const THREAD_RECORD_EXCEPTION_HANDLER_DEPTH_OFFSET: i32 = 112;
/// u64: the current activation's pop boundary, saved and restored on entry/exit.
pub const THREAD_RECORD_EXCEPTION_STACK_BASELINE_OFFSET: i32 = 120;
/// u64: the Python entries this thread ran, counted only by the checked build
/// (`MOLT_PROOF_WITNESSES=1`): every compiled function prologue adds one, and
/// a `CallbackFree` witness requires the count unchanged across its op.
/// Unchecked code never touches it.
pub const THREAD_RECORD_PYTHON_ENTRY_COUNT_OFFSET: i32 = 128;
/// u64: active stack depth with a spare lexical slot and tracing disabled.
/// An unaligned handler depth or a deeper baseline still requires a real entry.
pub const THREAD_RECORD_VIRTUAL_EXCEPTION_DEPTH_OFFSET: i32 = 136;
pub const NO_VIRTUAL_EXCEPTION_DEPTH: u64 = u64::MAX;

// A frame record: six header words, then the frame's homes. `base` is the
// homes base; every header word sits at a negative offset from it, so home
// and location accesses keep their offsets. Compiled code pushes and pops the
// record of a synchronous function inline (`frame_record::generate_frame_push`
// and `generate_frame_pop`); the runtime links every other frame.
pub const FRAME_RECORD_HEADER_BYTES: i64 = 48;
/// The caller's record base, or zero.
pub const FRAME_RECORD_PREV_OFFSET: i32 = -48;
/// The frame's function object, which the record owns one reference to; the
/// address of a runtime namespace block when `FRAME_RECORD_OWNED`.
pub const FRAME_RECORD_FUNCTION_OFFSET: i32 = -40;
/// The function's code object at entry, which an unowned record owns one
/// reference to.
pub const FRAME_RECORD_CODE_OFFSET: i32 = -32;
pub const FRAME_RECORD_FLAGS_OFFSET: i32 = -24;
/// The `FRAME_BINDINGS` payload the frame's observers share, owned, or zero.
pub const FRAME_RECORD_OBSERVER_OFFSET: i32 = -16;
/// An observer attached a payload: the pop retires it.
pub const FRAME_RECORD_OBSERVED: u64 = 1;
/// The runtime linked the record and owns its edges through a namespace block.
pub const FRAME_RECORD_OWNED: u64 = 2;
/// The record opened an arena chunk: its pop returns to the previous chunk.
pub const FRAME_RECORD_CHUNK_FIRST: u64 = 4;
/// A stateful activation's persistent record: storage outside the arena that
/// the activation's sidecar owns. Resume links it, suspend unlinks it. The
/// flags word of an initialized stateful record is exactly this bit.
pub const FRAME_RECORD_STATEFUL: u64 = 8;
/// A task's persistent frame record lives in its sidecar, whose address the
/// task header's aux word holds (every task has a sidecar): the record base's
/// offset from that address. molt-runtime `object/aux_header.rs` asserts it.
pub const SIDECAR_FRAME_RECORD_BASE_OFFSET: i32 = 136;
/// Function object fields the inline push reads (molt-runtime object/layout.rs
/// asserts both).
pub const FUNCTION_CODE_OFFSET: i32 = 32;
/// A function object's closure tuple, from its payload pointer: the lexical
/// environment a closure target's entry takes first. The runtime writes it
/// when it creates the function (molt-runtime object/layout.rs reads and
/// writes the slot through this constant).
pub const FUNCTION_CLOSURE_OFFSET: i32 = 24;
/// A code object's compiled slot id plus one; zero when it has none.
pub const CODE_FRAME_SLOT_OFFSET: i32 = 136;

/// A compiled function object's entry custody, passed to `molt_func_new` and
/// `molt_func_new_closure`: the entry adopts every Python argument. Zero: it
/// borrows them. The closure or runtime-context transport is never adopted.
pub const ENTRY_CUSTODY_ADOPTS: u64 = 1;

/// Why a function's declared parameter custody has no runtime entry encoding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryCustodyError {
    /// The function object's arity and closure form disagree with the
    /// referenced function's parameters.
    Signature,
    /// The custody vector does not name every parameter.
    Length,
    /// The closure transport parameter cannot be adopted.
    ClosureAdopted,
    /// Some Python parameters are adopted and others borrowed; the runtime
    /// encodes one custody for all of them.
    Mixed,
}

/// The runtime encoding of a compiled entry's declared parameter custody, for
/// the function object that `func_new`/`func_new_closure` creates.
/// `param_count` and `transferred` describe the referenced function's
/// parameters (`transferred` empty: all borrowed; otherwise one flag per
/// parameter, a leading closure transport first when `has_closure`);
/// `python_arity` is the function object's positional arity.
pub const fn function_entry_custody(
    has_closure: bool,
    python_arity: usize,
    param_count: usize,
    transferred: &[bool],
) -> Result<u64, EntryCustodyError> {
    let closure = if has_closure { 1 } else { 0 };
    if param_count != python_arity + closure {
        return Err(EntryCustodyError::Signature);
    }
    if transferred.is_empty() {
        return Ok(0);
    }
    if transferred.len() != param_count {
        return Err(EntryCustodyError::Length);
    }
    if has_closure && transferred[0] {
        return Err(EntryCustodyError::ClosureAdopted);
    }
    let mut adopted = 0;
    let mut index = closure;
    while index < param_count {
        if transferred[index] {
            adopted += 1;
        }
        index += 1;
    }
    if adopted == 0 {
        Ok(0)
    } else if adopted == python_arity {
        Ok(ENTRY_CUSTODY_ADOPTS)
    } else {
        Err(EntryCustodyError::Mixed)
    }
}

/// A compiled function's entry custody, derived once from its own parameter
/// declaration: the function-object shape it was declared for, and the
/// runtime word or why it has none. Backends key it by function name and
/// read it at each `func_new`/`func_new_closure` naming the function. A task
/// constructor (a `func_new` with a task kind) borrows without it: its
/// arguments enter through the task trampoline, and its target's parameters
/// describe the task, not the call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EntryCustodyDeclaration {
    has_closure: bool,
    python_arity: usize,
    custody: Result<u64, EntryCustodyError>,
}

impl EntryCustodyDeclaration {
    /// From the declared parameters (`transferred` as for
    /// [`function_entry_custody`]).
    pub const fn declare(has_closure: bool, param_count: usize, transferred: &[bool]) -> Self {
        let python_arity = param_count.saturating_sub(if has_closure { 1 } else { 0 });
        Self {
            has_closure,
            python_arity,
            custody: function_entry_custody(has_closure, python_arity, param_count, transferred),
        }
    }

    /// The runtime word for a function object created with (`has_closure`)
    /// or without a closure transport and `arity` Python arguments.
    pub const fn encode(self, has_closure: bool, arity: usize) -> Result<u64, EntryCustodyError> {
        if self.has_closure != has_closure || self.python_arity != arity {
            return Err(EntryCustodyError::Signature);
        }
        self.custody
    }
}

/// Every frame-binding fact generated code hardcodes, one per byte: home words
/// and bytes, kind and bits offsets, the five kinds (four bits each), the
/// reference bit and the adopting entry custody. Fingerprinted with the header
/// facts, so an object and a runtime built with different frame ABIs never
/// link.
pub const fn frame_binding_abi_word() -> u64 {
    (FRAME_HOME_WORDS as u64)
        | ((FRAME_HOME_BYTES as u64) << 8)
        | ((FRAME_HOME_KIND_OFFSET as u64) << 16)
        | ((FRAME_HOME_BITS_OFFSET as u64) << 24)
        | ((FRAME_HOME_PLAIN as u64) << 32)
        | ((FRAME_HOME_RAW_INT as u64) << 36)
        | ((FRAME_HOME_CELL as u64) << 40)
        | ((FRAME_HOME_PRIVATE_CELL as u64) << 44)
        | ((FRAME_HOME_UNBOUND as u64) << 48)
        | ((FRAME_HOME_HOLDS_REFERENCE as u64) << 52)
        | (ENTRY_CUSTODY_ADOPTS << 56)
        | (((-FRAME_LOCATION_OFFSET) as u64) << 60)
}

const _: () = assert!(
    FRAME_HOME_WORDS < 256
        && 0 < FRAME_HOME_BYTES
        && FRAME_HOME_BYTES < 256
        && FRAME_HOME_BYTES == (FRAME_HOME_WORDS * 8) as i64
        && 0 <= FRAME_HOME_KIND_OFFSET
        && FRAME_HOME_KIND_OFFSET < 256
        && 0 <= FRAME_HOME_BITS_OFFSET
        && FRAME_HOME_BITS_OFFSET < 256
        && 0 <= FRAME_HOME_UNBOUND
        && FRAME_HOME_UNBOUND < 16
        && 0 < FRAME_HOME_PLAIN
        && FRAME_HOME_PLAIN < 16
        && 0 < FRAME_HOME_RAW_INT
        && FRAME_HOME_RAW_INT < 16
        && 0 < FRAME_HOME_CELL
        && FRAME_HOME_CELL < 16
        && 0 < FRAME_HOME_PRIVATE_CELL
        && FRAME_HOME_PRIVATE_CELL < 16
        && ENTRY_CUSTODY_ADOPTS < 16
        && 0 < -FRAME_LOCATION_OFFSET
        && -FRAME_LOCATION_OFFSET < 16
        && FRAME_HOME_PLAIN & FRAME_HOME_HOLDS_REFERENCE != 0
        && FRAME_HOME_CELL & FRAME_HOME_HOLDS_REFERENCE != 0
        && FRAME_HOME_PRIVATE_CELL & FRAME_HOME_HOLDS_REFERENCE != 0
        && FRAME_HOME_RAW_INT & FRAME_HOME_HOLDS_REFERENCE == 0
        && FRAME_HOME_UNBOUND & FRAME_HOME_HOLDS_REFERENCE == 0,
    "frame binding ABI facts must fit their fingerprint bytes and reference bit",
);

pub const HEADER_SIZE_BYTES: i32 = 24;
pub const HEADER_ALLOC_ALIGN_BYTES: usize = 8;
pub const HEADER_TYPE_ID_OFFSET: i32 = -HEADER_SIZE_BYTES;
pub const HEADER_REFCOUNT_OFFSET: i32 = -(HEADER_SIZE_BYTES - 4);
pub const HEADER_FLAGS_OFFSET: i32 = -(HEADER_SIZE_BYTES - 8);
pub const HEADER_AUX_KIND_OFFSET: i32 = -10;
pub const HEADER_AUX_OFFSET: i32 = -8;

pub const HEADER_AUX_KIND_NONE: u16 = 0;
pub const HEADER_AUX_KIND_CLASS_INLINE: u16 = 1;
pub const HEADER_AUX_KIND_STATE_INLINE: u16 = 2;
pub const HEADER_AUX_KIND_SIDECAR: u16 = 3;

pub const HEADER_CLASS_WORD_BORROWED: u64 = 1;
pub const HEADER_CLASS_WORD_TAG_MASK: u64 = 0x7;
pub const HEADER_CLASS_WORD_BITS_MASK: u64 = !HEADER_CLASS_WORD_TAG_MASK;

pub const HEADER_FLAG_HAS_PTRS: u32 = 1;
/// A kind-scoped bit (bit 22). On a `TYPE_ID_OBJECT` instance: the instance
/// has had an instance dictionary. The runtime sets it at the one place a
/// dictionary is published (`instance_set_dict_bits`) and never clears it,
/// so a clear bit proves no dictionary owns an inferred field and compiled
/// field code may use the inline word (`field_slot`). On a `TYPE_ID_TYPE`
/// class the same bit means "declares `__del__`"; every reader tests the
/// type id first. Every one of the 32 flag bits is taken, and the two kinds
/// are disjoint, so the two meanings never meet on one object.
pub const HEADER_FLAG_HAS_INSTANCE_DICT: u32 = 1 << 22;
pub const HEADER_FLAG_IMMORTAL: u32 = 1 << 15;
/// A scheduler retain owns the object besides its counted owners.
pub const HEADER_FLAG_SPAWN_RETAIN: u32 = 1 << 4;
/// The allocation reserved a GC head before its header.
pub const HEADER_FLAG_GC_HEAD: u32 = 1 << 11;
/// The collector counted the allocation toward generation 0.
pub const HEADER_FLAG_GC_ACCOUNTED: u32 = 1 << 14;
/// Caller-managed (stack or arena) storage, not the allocator's.
pub const HEADER_FLAG_SCOPED: u32 = 1 << 21;
/// A weak reference names the object.
pub const HEADER_FLAG_HAS_WEAKREF: u32 = 1 << 24;
pub const HEADER_FLAG_HAS_ABI_VIEW: u32 = 1 << 27;
pub const HEADER_FLAG_DEALLOCATING: u32 = 1 << 30;
pub const HEADER_FLAG_CONTAINS_REFS: u32 = 1 << 19;
/// Two-phase lifecycle publication bit. Objects remain invisible to collector
/// snapshots until initialization clears this bit with Release ordering.
pub const HEADER_FLAG_GC_UNPUBLISHED: u32 = 1 << 29;
pub const IMMORTAL_REFCOUNT: u32 = u32::MAX;
/// Count-word bit that places every owner transition under runtime custody.
/// Compiled plain sites test the count word alone, so this bit, not a flag
/// load, is what rejects C-view, deallocating and immortal objects there.
/// The immortal sentinel has it set by construction.
pub const REFCOUNT_RUNTIME_CUSTODY: u32 = 1 << 31;
/// Owner-count bits of a mortal count word.
pub const REFCOUNT_OWNER_MASK: u32 = !REFCOUNT_RUNTIME_CUSTODY;
/// Exclusive owner-count bound. A mortal word with custody can therefore never
/// spell `IMMORTAL_REFCOUNT`.
pub const REFCOUNT_OWNER_LIMIT: u32 = REFCOUNT_OWNER_MASK;
/// Header flags whose presence requires runtime custody of the count word.
/// `MoltHeader`'s flag mutators are the sole producer of the custody bit.
pub const HEADER_FLAGS_REFCOUNT_CUSTODY: u32 =
    HEADER_FLAG_IMMORTAL | HEADER_FLAG_HAS_ABI_VIEW | HEADER_FLAG_DEALLOCATING;
/// Compiled sites update plain owner counts only inside this window: retain
/// for counts `1..=WINDOW`, release for `2..=WINDOW + 1`. Everything else,
/// including the custody bit, the terminal edge and overflow, is the runtime's.
pub const COMPILED_PLAIN_REFCOUNT_WINDOW: u64 = 1 << 30;

const _: () = {
    assert!(IMMORTAL_REFCOUNT & REFCOUNT_RUNTIME_CUSTODY != 0);
    assert!(COMPILED_PLAIN_REFCOUNT_WINDOW + 1 < REFCOUNT_OWNER_LIMIT as u64);
};

/// Owner count of a stored word: the immortal sentinel is preserved, the
/// custody bit is not part of the count.
#[inline(always)]
pub const fn refcount_word_owners(word: u32) -> u32 {
    if word == IMMORTAL_REFCOUNT {
        word
    } else {
        word & REFCOUNT_OWNER_MASK
    }
}

/// Store `owners` while keeping the custody bit of `word`.
#[inline(always)]
pub const fn refcount_word_with_owners(word: u32, owners: u32) -> u32 {
    if owners == IMMORTAL_REFCOUNT {
        owners
    } else {
        owners | (word & REFCOUNT_RUNTIME_CUSTODY)
    }
}

/// Buffer2D payload words, checked next to the runtime storage definition.
pub const BUFFER2D_ROWS_OFFSET: i32 = 0;
pub const BUFFER2D_COLS_OFFSET: i32 = 8;
pub const BUFFER2D_STORAGE_TAG_OFFSET: i32 = 16;
pub const BUFFER2D_STORAGE_DATA_OFFSET: i32 = 24;
/// Packed now points at cells directly. The old packed tag pointed to a vector.
pub const BUFFER2D_STORAGE_PACKED: u64 = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GeneratedObjectAbiFacts {
    pub header_size: i32,
    pub header_align: usize,
    pub type_id_offset: i32,
    pub refcount_offset: i32,
    pub flags_offset: i32,
    pub aux_kind_offset: i32,
    pub aux_offset: i32,
    pub aux_kind_class_inline: u16,
    pub aux_kind_none: u16,
    pub aux_kind_state_inline: u16,
    pub aux_kind_sidecar: u16,
    pub class_word_borrowed: u64,
    pub class_word_tag_mask: u64,
    pub class_word_bits_mask: u64,
    pub flag_has_ptrs: u32,
    pub flag_immortal: u32,
    pub flag_contains_refs: u32,
    pub flag_gc_unpublished: u32,
    pub qnan: u64,
    pub float_first_tag_boundary: u64,
    pub tag_mask: u64,
    pub tag_ptr: u64,
    pub pointer_mask: u64,
    pub pointer_payload_bits: u32,
    pub tag_field_shift: i64,
    pub special_tag_base: i64,
    pub special_tag_limit: i64,
    pub immortal_refcount: u32,
    pub generator_control_bytes: i32,
    pub list_storage_data_offset: i32,
    pub list_storage_len_offset: i32,
    pub inline_int_bias: i64,
    pub inline_int_limit: i64,
    pub int_mask: u64,
    pub int_min_inline: i64,
    pub int_max_inline: i64,
    pub int_shift: i64,
    pub int_sign_bit: u64,
    pub int_width: u64,
    pub qnan_tag_mask: i64,
    pub qnan_tag_int: i64,
    pub qnan_tag_bool: i64,
    pub qnan_tag_none: i64,
    pub qnan_tag_ptr: i64,
    pub qnan_tag_pending: i64,
    pub tag_int: u64,
    pub tag_bool: u64,
    pub tag_none: u64,
    pub tag_pending: u64,
    pub task_kind_future: i64,
    pub task_kind_generator: i64,
    pub task_kind_coroutine: i64,
    pub type_id_object: u32,
    pub type_id_function: u32,
    pub type_id_type: u32,
    pub type_id_list_bool: u32,
    pub frame_binding_abi: u64,
    pub generator_resume_returned: i64,
    pub thread_record_exception_pending_offset: i32,
    pub thread_record_pending_invocation_offset: i32,
    pub thread_record_pending_work_ptr_offset: i32,
    pub thread_record_pending_work_word_bytes: u32,
    pub refcount_runtime_custody: u32,
    pub refcount_owner_limit: u32,
    pub compiled_plain_refcount_window: u64,
    pub flags_refcount_custody: u32,
    pub attached_context_schema_fingerprint: u64,
    pub attached_context_argument_position: u32,
    pub attached_context_argument_carrier_bytes: u32,
    pub attached_context_header_size: u32,
    pub attached_context_header_align: u32,
    pub attached_context_thread_record_offset: i32,
    pub flag_has_instance_dict: u32,
    pub runtime_callable_key_scheme: u64,
    pub buffer2d_type_id: u32,
    pub buffer2d_rows_offset: i32,
    pub buffer2d_cols_offset: i32,
    pub buffer2d_storage_tag_offset: i32,
    pub buffer2d_storage_data_offset: i32,
    pub buffer2d_storage_packed: u64,
    pub thread_record_exception_handler_depth_offset: i32,
    pub thread_record_exception_stack_baseline_offset: i32,
    pub thread_record_virtual_exception_depth_offset: i32,
    pub no_virtual_exception_depth: u64,
    pub thread_record_python_entry_count_offset: i32,
}

impl GeneratedObjectAbiFacts {
    pub const fn words(self) -> [u64; 85] {
        [
            self.header_size as i64 as u64,
            self.header_align as u64,
            self.type_id_offset as i64 as u64,
            self.refcount_offset as i64 as u64,
            self.flags_offset as i64 as u64,
            self.aux_kind_offset as i64 as u64,
            self.aux_offset as i64 as u64,
            self.aux_kind_class_inline as u64,
            self.aux_kind_none as u64,
            self.aux_kind_state_inline as u64,
            self.aux_kind_sidecar as u64,
            self.class_word_borrowed,
            self.class_word_tag_mask,
            self.class_word_bits_mask,
            self.flag_has_ptrs as u64,
            self.flag_immortal as u64,
            self.flag_contains_refs as u64,
            self.flag_gc_unpublished as u64,
            self.qnan,
            self.float_first_tag_boundary,
            self.tag_mask,
            self.tag_ptr,
            self.pointer_mask,
            self.pointer_payload_bits as u64,
            self.tag_field_shift as u64,
            self.special_tag_base as u64,
            self.special_tag_limit as u64,
            self.immortal_refcount as u64,
            self.generator_control_bytes as i64 as u64,
            self.list_storage_data_offset as i64 as u64,
            self.list_storage_len_offset as i64 as u64,
            self.inline_int_bias as u64,
            self.inline_int_limit as u64,
            self.int_mask,
            self.int_min_inline as u64,
            self.int_max_inline as u64,
            self.int_shift as u64,
            self.int_sign_bit,
            self.int_width,
            self.qnan_tag_mask as u64,
            self.qnan_tag_int as u64,
            self.qnan_tag_bool as u64,
            self.qnan_tag_none as u64,
            self.qnan_tag_ptr as u64,
            self.qnan_tag_pending as u64,
            self.tag_int,
            self.tag_bool,
            self.tag_none,
            self.tag_pending,
            self.task_kind_future as u64,
            self.task_kind_generator as u64,
            self.task_kind_coroutine as u64,
            self.type_id_object as u64,
            self.type_id_function as u64,
            self.type_id_type as u64,
            self.type_id_list_bool as u64,
            self.frame_binding_abi,
            self.generator_resume_returned as u64,
            self.thread_record_exception_pending_offset as i64 as u64,
            self.thread_record_pending_invocation_offset as i64 as u64,
            self.thread_record_pending_work_ptr_offset as i64 as u64,
            self.thread_record_pending_work_word_bytes as u64,
            self.refcount_runtime_custody as u64,
            self.refcount_owner_limit as u64,
            self.compiled_plain_refcount_window,
            self.flags_refcount_custody as u64,
            self.attached_context_schema_fingerprint,
            self.attached_context_argument_position as u64,
            self.attached_context_argument_carrier_bytes as u64,
            self.attached_context_header_size as u64,
            self.attached_context_header_align as u64,
            self.attached_context_thread_record_offset as i64 as u64,
            self.flag_has_instance_dict as u64,
            self.runtime_callable_key_scheme,
            self.buffer2d_type_id as u64,
            self.buffer2d_rows_offset as u64,
            self.buffer2d_cols_offset as u64,
            self.buffer2d_storage_tag_offset as u64,
            self.buffer2d_storage_data_offset as u64,
            self.buffer2d_storage_packed,
            self.thread_record_exception_handler_depth_offset as u64,
            self.thread_record_exception_stack_baseline_offset as u64,
            self.thread_record_virtual_exception_depth_offset as u64,
            self.no_virtual_exception_depth,
            self.thread_record_python_entry_count_offset as u64,
        ]
    }

    pub const fn fingerprint(self) -> u64 {
        fingerprint_words(self.words())
    }
}

pub const fn fingerprint_words<const N: usize>(facts: [u64; N]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut fact_index = 0;
    while fact_index < facts.len() {
        let bytes = facts[fact_index].to_le_bytes();
        let mut byte_index = 0;
        while byte_index < bytes.len() {
            hash = (hash ^ bytes[byte_index] as u64).wrapping_mul(0x0000_0100_0000_01b3);
            byte_index += 1;
        }
        fact_index += 1;
    }
    hash
}

pub const GENERATED_OBJECT_ABI_FACTS: GeneratedObjectAbiFacts = GeneratedObjectAbiFacts {
    header_size: HEADER_SIZE_BYTES,
    header_align: HEADER_ALLOC_ALIGN_BYTES,
    type_id_offset: HEADER_TYPE_ID_OFFSET,
    refcount_offset: HEADER_REFCOUNT_OFFSET,
    flags_offset: HEADER_FLAGS_OFFSET,
    aux_kind_offset: HEADER_AUX_KIND_OFFSET,
    aux_offset: HEADER_AUX_OFFSET,
    aux_kind_class_inline: HEADER_AUX_KIND_CLASS_INLINE,
    aux_kind_none: HEADER_AUX_KIND_NONE,
    aux_kind_state_inline: HEADER_AUX_KIND_STATE_INLINE,
    aux_kind_sidecar: HEADER_AUX_KIND_SIDECAR,
    class_word_borrowed: HEADER_CLASS_WORD_BORROWED,
    class_word_tag_mask: HEADER_CLASS_WORD_TAG_MASK,
    class_word_bits_mask: HEADER_CLASS_WORD_BITS_MASK,
    flag_has_ptrs: HEADER_FLAG_HAS_PTRS,
    flag_immortal: HEADER_FLAG_IMMORTAL,
    flag_contains_refs: HEADER_FLAG_CONTAINS_REFS,
    flag_gc_unpublished: HEADER_FLAG_GC_UNPUBLISHED,
    qnan: QNAN,
    float_first_tag_boundary: FIRST_TAG_BOUNDARY,
    tag_mask: TAG_MASK,
    tag_ptr: TAG_PTR,
    pointer_mask: POINTER_MASK,
    pointer_payload_bits: POINTER_PAYLOAD_BITS,
    tag_field_shift: TAG_FIELD_SHIFT,
    special_tag_base: SPECIAL_TAG_BASE,
    special_tag_limit: SPECIAL_TAG_LIMIT,
    immortal_refcount: IMMORTAL_REFCOUNT,
    generator_control_bytes: GENERATOR_CONTROL_BYTES,
    list_storage_data_offset: LIST_STORAGE_DATA_OFFSET,
    list_storage_len_offset: LIST_STORAGE_LEN_OFFSET,
    inline_int_bias: INLINE_INT_BIAS,
    inline_int_limit: INLINE_INT_LIMIT,
    int_mask: INT_MASK,
    int_min_inline: INT_MIN_INLINE,
    int_max_inline: INT_MAX_INLINE,
    int_shift: INT_SHIFT,
    int_sign_bit: INT_SIGN_BIT,
    int_width: INT_WIDTH,
    qnan_tag_mask: QNAN_TAG_MASK_I64,
    qnan_tag_int: QNAN_TAG_INT_I64,
    qnan_tag_bool: QNAN_TAG_BOOL_I64,
    qnan_tag_none: QNAN_TAG_NONE_I64,
    qnan_tag_ptr: QNAN_TAG_PTR_I64,
    qnan_tag_pending: QNAN_TAG_PENDING_I64,
    tag_int: TAG_INT,
    tag_bool: TAG_BOOL,
    tag_none: TAG_NONE,
    tag_pending: TAG_PENDING,
    task_kind_future: TASK_KIND_FUTURE,
    task_kind_generator: TASK_KIND_GENERATOR,
    task_kind_coroutine: TASK_KIND_COROUTINE,
    type_id_object: TYPE_ID_OBJECT,
    type_id_function: TYPE_ID_FUNCTION,
    type_id_type: TYPE_ID_TYPE,
    type_id_list_bool: TYPE_ID_LIST_BOOL,
    frame_binding_abi: frame_binding_abi_word(),
    generator_resume_returned: GENERATOR_RESUME_RETURNED,
    thread_record_exception_pending_offset: THREAD_RECORD_EXCEPTION_PENDING_OFFSET,
    thread_record_pending_invocation_offset: THREAD_RECORD_PENDING_INVOCATION_OFFSET,
    thread_record_pending_work_ptr_offset: THREAD_RECORD_PENDING_WORK_PTR_OFFSET,
    thread_record_pending_work_word_bytes: THREAD_RECORD_PENDING_WORK_WORD_BYTES,
    refcount_runtime_custody: REFCOUNT_RUNTIME_CUSTODY,
    refcount_owner_limit: REFCOUNT_OWNER_LIMIT,
    compiled_plain_refcount_window: COMPILED_PLAIN_REFCOUNT_WINDOW,
    flags_refcount_custody: HEADER_FLAGS_REFCOUNT_CUSTODY,
    attached_context_schema_fingerprint: ATTACHED_EXECUTION_CONTEXT_ABI_FINGERPRINT,
    attached_context_argument_position: ATTACHED_CONTEXT_ARGUMENT_POSITION,
    attached_context_argument_carrier_bytes: ATTACHED_CONTEXT_ARGUMENT_CARRIER_BYTES,
    attached_context_header_size: core::mem::size_of::<AttachedExecutionContextStorage>() as u32,
    attached_context_header_align: core::mem::align_of::<AttachedExecutionContextStorage>() as u32,
    attached_context_thread_record_offset: ATTACHED_CONTEXT_THREAD_RECORD_OFFSET,
    flag_has_instance_dict: HEADER_FLAG_HAS_INSTANCE_DICT,
    runtime_callable_key_scheme: RUNTIME_CALLABLE_KEY_SCHEME,
    buffer2d_type_id: TYPE_ID_BUFFER2D,
    buffer2d_rows_offset: BUFFER2D_ROWS_OFFSET,
    buffer2d_cols_offset: BUFFER2D_COLS_OFFSET,
    buffer2d_storage_tag_offset: BUFFER2D_STORAGE_TAG_OFFSET,
    buffer2d_storage_data_offset: BUFFER2D_STORAGE_DATA_OFFSET,
    buffer2d_storage_packed: BUFFER2D_STORAGE_PACKED,
    thread_record_exception_handler_depth_offset: THREAD_RECORD_EXCEPTION_HANDLER_DEPTH_OFFSET,
    thread_record_exception_stack_baseline_offset: THREAD_RECORD_EXCEPTION_STACK_BASELINE_OFFSET,
    thread_record_virtual_exception_depth_offset: THREAD_RECORD_VIRTUAL_EXCEPTION_DEPTH_OFFSET,
    no_virtual_exception_depth: NO_VIRTUAL_EXCEPTION_DEPTH,
    thread_record_python_entry_count_offset: THREAD_RECORD_PYTHON_ENTRY_COUNT_OFFSET,
};

/// The runtime callable identity scheme that generated code embeds (HF-881):
/// `key = KEY_BASE | (fmix64(fnv1a64(name)) >> 24)`, passed with its target
/// to `molt_func_new_builtin(key, target, trampoline, arity)`. The word is the
/// key of that constructor's own name, so a change to the hash or the base
/// changes it; the revision that binds it also binds the key-with-target call.
pub const RUNTIME_CALLABLE_KEY_SCHEME: u64 = runtime_callable_key("molt_func_new_builtin");

/// Ratchet binding every hardcoded generated-code header fact. A layout/offset
/// change fails compilation until this value and both link symbols are bumped.
/// Revision 2 also binds the execution contract: native flags are always
/// atomic, while the refcount word is selected by concurrency mode. Revision 3
/// binds the frame-binding homes and the function-object entry custody that
/// generated code addresses (`frame_binding_abi_word`); the value continues
/// revision 2's FNV-1a state over that one appended word. Revision 4 removes
/// signed pointer reconstruction: all 48 payload bits form an unsigned user
/// address, including bit 47 on AArch64. Revision 5 binds the generator poll
/// protocol: a body returns its yielded or returned value with no
/// `(value, done)` tuple and reports completion through
/// `GENERATOR_RESUME_RETURNED`, one appended word. Old generated code cannot
/// link to it. Revision 6 binds the thread-record prefix offsets and pending-work
/// word width. A compiler reading the work-word pointer must never link to an
/// older runtime whose recursion-depth field occupied that offset. Revision 7
/// had two independent bindings on parallel lanes, and neither may link here:
/// the count-word custody encoding, owner bound, inline window and custody
/// flags (`molt_generated_object_abi_69bab6cda2adac1b_*_v7`), and the
/// code-location word immediately before every lent frame-home base
/// (`molt_generated_object_abi_16b12518d4094b67_*_v7`). Revision 8 (main) binds
/// both. Lane HF-198's revisions 8 and 9 bound the generated attached-context
/// schema, hidden machine argument and permanent context header, and corrected
/// raw buffer-close/native-completion classification. Revision 10 joins main's
/// revision 8 with lane HF-198's revision 9; every older binding fails link
/// admission. Revision 12 binds the tag-boundary float test (runtime spec 2.1.1,
/// HF-833). Revision 11 bound the attached-context schema without the WASM
/// table-base setter: runtime callables are keys, so no host publishes a
/// table base (HF-699 E2). Revision 13 binds `molt_run_program_entry` as a
/// boundary entry: the launch passes it the context, so the attached-context
/// schema no longer lists it (program stack, call_anatomy 4.2). Revision 14 binds
/// `HEADER_FLAG_HAS_INSTANCE_DICT`, which compiled field reads and stores test
/// (`field_slot`), one appended word. Revision 15 binds the runtime callable
/// key scheme (`RUNTIME_CALLABLE_KEY_SCHEME`, HF-881), one appended word: a
/// runtime callable's identity is its catalog key, and compiled `builtin_func`
/// passes the key with its target, so an older object that passes a code
/// address as identity, or three constructor arguments, cannot link.
/// Revision 16 binds the packed Buffer2D header and storage words.
/// Revision 17 retires Wasm's eager intrinsic manifest from the shared ABI.
/// Revision 18 binds Buffer2D's direct cell pointer and its distinct packed tag.
/// Revision 19 binds the exception depth and baseline of the thread record.
/// Revision 20 binds the active stack's virtual lexical entry admission.
/// Revision 21 binds the checked build's Python entry count word, which
/// moves the virtual exception depth from 128 to 136.
pub const GENERATED_OBJECT_ABI_FINGERPRINT_V21: u64 = 0x0e00_f452_67b0_2019;
const _: () = assert!(
    GENERATED_OBJECT_ABI_FACTS.fingerprint() == GENERATED_OBJECT_ABI_FINGERPRINT_V21,
    "native generated-object ABI changed: bump the fingerprint revision and link symbols",
);
/// Link witnesses use this spelling in both the emitter and runtime producer.
#[macro_export]
macro_rules! generated_object_abi_link_symbol {
    ($mode:literal) => {
        concat!("molt_generated_object_abi_0e00f45267b02019_", $mode, "_v21")
    };
}
pub const GENERATED_OBJECT_ABI_GIL_SYMBOL: &str = generated_object_abi_link_symbol!("gil");
pub const GENERATED_OBJECT_ABI_FREE_THREADED_SYMBOL: &str =
    generated_object_abi_link_symbol!("free_threaded");
/// Compile-time authority consumed by runtime storage and generated native
/// access. Cargo feature unification may enable this through any dependency;
/// consumers must branch on this value rather than a crate-local feature.
pub const MOLT_FLAGS_ATOMIC: bool = cfg!(not(target_arch = "wasm32"));
pub const MOLT_REFCOUNT_ATOMIC: bool =
    cfg!(all(not(target_arch = "wasm32"), feature = "free-threaded"));
pub const GENERATED_OBJECT_ABI_SYMBOL: &str = if MOLT_REFCOUNT_ATOMIC {
    GENERATED_OBJECT_ABI_FREE_THREADED_SYMBOL
} else {
    GENERATED_OBJECT_ABI_GIL_SYMBOL
};

macro_rules! define_header_word {
    ($name:ident, atomic = $atomic:meta, cell = $cell:meta) => {
        #[cfg($atomic)]
        #[repr(transparent)]
        struct $name(core::sync::atomic::AtomicU32);

        #[cfg($cell)]
        #[repr(transparent)]
        struct $name(core::cell::Cell<u32>);

        impl $name {
            #[inline(always)]
            const fn new(value: u32) -> Self {
                #[cfg($atomic)]
                {
                    Self(core::sync::atomic::AtomicU32::new(value))
                }
                #[cfg($cell)]
                {
                    Self(core::cell::Cell::new(value))
                }
            }

            #[inline(always)]
            fn load(&self, order: core::sync::atomic::Ordering) -> u32 {
                #[cfg($atomic)]
                {
                    self.0.load(order)
                }
                #[cfg($cell)]
                {
                    let _ = order;
                    self.0.get()
                }
            }

            #[inline(always)]
            fn store(&self, value: u32, order: core::sync::atomic::Ordering) {
                #[cfg($atomic)]
                self.0.store(value, order);
                #[cfg($cell)]
                {
                    let _ = order;
                    self.0.set(value);
                }
            }
        }
    };
}

define_header_word!(
    FlagWord,
    atomic = not(target_arch = "wasm32"),
    cell = target_arch = "wasm32"
);

impl FlagWord {
    #[inline(always)]
    fn fetch_or(&self, value: u32, order: core::sync::atomic::Ordering) -> u32 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.0.fetch_or(value, order)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = order;
            let previous = self.0.get();
            self.0.set(previous | value);
            previous
        }
    }

    #[inline(always)]
    fn fetch_and(&self, value: u32, order: core::sync::atomic::Ordering) -> u32 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.0.fetch_and(value, order)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = order;
            let previous = self.0.get();
            self.0.set(previous & value);
            previous
        }
    }

    #[inline(always)]
    fn compare_exchange(
        &self,
        current: u32,
        new: u32,
        success: core::sync::atomic::Ordering,
        failure: core::sync::atomic::Ordering,
    ) -> Result<u32, u32> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.0.compare_exchange(current, new, success, failure)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (success, failure);
            let observed = self.0.get();
            if observed == current {
                self.0.set(new);
                Ok(observed)
            } else {
                Err(observed)
            }
        }
    }
}

impl RefCountWord {
    #[inline(always)]
    fn compare_exchange_weak(
        &self,
        current: u32,
        new: u32,
        success: core::sync::atomic::Ordering,
        failure: core::sync::atomic::Ordering,
    ) -> Result<u32, u32> {
        #[cfg(all(not(target_arch = "wasm32"), feature = "free-threaded"))]
        {
            self.0.compare_exchange_weak(current, new, success, failure)
        }
        #[cfg(any(target_arch = "wasm32", not(feature = "free-threaded")))]
        {
            let _ = (success, failure);
            let observed = self.0.get();
            if observed == current {
                self.0.set(new);
                Ok(observed)
            } else {
                Err(observed)
            }
        }
    }

    #[inline(always)]
    fn acquire_fence() {
        #[cfg(all(not(target_arch = "wasm32"), feature = "free-threaded"))]
        core::sync::atomic::fence(core::sync::atomic::Ordering::Acquire);
    }
}
define_header_word!(
    RefCountWord,
    atomic = all(not(target_arch = "wasm32"), feature = "free-threaded"),
    cell = any(target_arch = "wasm32", not(feature = "free-threaded"))
);

/// ABI-stable header flag storage. Native scheduler workers can read and
/// transition task flags before acquiring the GIL, so flags remain atomic on
/// every native mode; wasm32 uses a zero-overhead cell.
/// Runtime helpers own semantic memory orderings; this type owns the target
/// representation and primitive operations.
#[repr(transparent)]
pub struct MoltFlags(FlagWord);

impl MoltFlags {
    #[inline(always)]
    pub const fn new(value: u32) -> Self {
        Self(FlagWord::new(value))
    }

    #[inline(always)]
    pub const fn new_unpublished(value: u32) -> Self {
        Self::new(value | HEADER_FLAG_GC_UNPUBLISHED)
    }

    #[inline(always)]
    pub fn load(&self, order: core::sync::atomic::Ordering) -> u32 {
        self.0.load(order)
    }

    #[inline(always)]
    pub fn store(&self, value: u32, order: core::sync::atomic::Ordering) {
        self.0.store(value, order);
    }

    #[inline(always)]
    pub fn fetch_or(&self, value: u32, order: core::sync::atomic::Ordering) -> u32 {
        self.0.fetch_or(value, order)
    }

    #[inline(always)]
    pub fn fetch_and(&self, value: u32, order: core::sync::atomic::Ordering) -> u32 {
        self.0.fetch_and(value, order)
    }

    #[inline(always)]
    pub fn compare_exchange(
        &self,
        current: u32,
        new: u32,
        success: core::sync::atomic::Ordering,
        failure: core::sync::atomic::Ordering,
    ) -> Result<u32, u32> {
        self.0.compare_exchange(current, new, success, failure)
    }

    /// Apply `(old | set) & !clear` as one coherent metadata transition with
    /// relaxed ordering. This is for flag facts whose payload visibility is
    /// guarded by object publication or another lock.
    #[inline(always)]
    pub fn update_relaxed(&self, set: u32, clear: u32) -> u32 {
        self.update_ordered(
            set,
            clear,
            core::sync::atomic::Ordering::Relaxed,
            core::sync::atomic::Ordering::Relaxed,
        )
    }

    /// Apply one state-machine transition with acquire/release synchronization.
    /// This class is reserved for flags that themselves publish or consume
    /// cross-thread state.
    #[inline(always)]
    pub fn update_synchronized(&self, set: u32, clear: u32) -> u32 {
        self.update_ordered(
            set,
            clear,
            core::sync::atomic::Ordering::AcqRel,
            core::sync::atomic::Ordering::Acquire,
        )
    }

    #[inline(always)]
    fn update_ordered(
        &self,
        set: u32,
        clear: u32,
        success: core::sync::atomic::Ordering,
        failure: core::sync::atomic::Ordering,
    ) -> u32 {
        let mut observed = self.load(failure);
        loop {
            let updated = (observed | set) & !clear;
            if updated == observed {
                return observed;
            }
            match self.compare_exchange(observed, updated, success, failure) {
                Ok(previous) => return previous,
                Err(actual) => observed = actual,
            }
        }
    }

    /// Publish every initialized field to collectors and lock-free readers.
    #[inline(always)]
    pub fn publish_initialized(&self) {
        let _ = self.fetch_and(
            !HEADER_FLAG_GC_UNPUBLISHED,
            core::sync::atomic::Ordering::Release,
        );
    }

    /// Acquire the initialization publication before a collector reads edges.
    #[inline(always)]
    pub fn is_published(&self) -> bool {
        self.load(core::sync::atomic::Ordering::Acquire) & HEADER_FLAG_GC_UNPUBLISHED == 0
    }
}

const _: () = {
    assert!(core::mem::size_of::<MoltFlags>() == core::mem::size_of::<u32>());
    assert!(core::mem::align_of::<MoltFlags>() == core::mem::align_of::<u32>());
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetainError {
    Zero,
    Immortal,
    Deallocating,
    Overflow,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RefCountRelease {
    previous: u32,
}

/// Linear authority for the sole finalizer/weakref revival pin.
///
/// A token can be minted only by an exact-baseline open on its borrowed
/// refcount. It is intentionally not `Copy` or `Clone`: closing consumes the
/// token, so safe callers cannot subtract the internal pin twice or apply it to
/// a different object.
#[must_use = "an opened revival window must be closed or deliberately leaked"]
pub struct RefCountRevivalWindow<'a> {
    ref_count: &'a MoltRefCount,
    baseline: u32,
}

impl RefCountRevivalWindow<'_> {
    #[inline(always)]
    pub const fn baseline(&self) -> u32 {
        self.baseline
    }

    /// Record a stable ABI-view hold published while this window was open.
    #[inline(always)]
    pub fn record_stable_view_hold(&mut self) -> Result<u32, u32> {
        if self.baseline != 1 {
            return Err(self.baseline);
        }
        self.baseline = 2;
        Ok(self.baseline)
    }

    /// Consume the window authority and remove exactly its internal pin.
    #[inline(always)]
    pub fn close(self) -> Result<u32, u32> {
        self.ref_count.close_revival_window(self.baseline)
    }
}

impl RefCountRelease {
    #[inline(always)]
    pub const fn previous(self) -> u32 {
        self.previous
    }

    #[inline(always)]
    pub const fn next(self) -> u32 {
        self.previous - 1
    }

    #[inline(always)]
    pub const fn reached_zero(self) -> bool {
        self.previous == 1
    }
}

/// Pure transition authority shared by runtime storage, tests, and formal proof.
#[inline(always)]
pub const fn retain_next(current: u32, count: u32, deallocating: bool) -> Result<u32, RetainError> {
    if current == 0 {
        return Err(RetainError::Zero);
    }
    if current == IMMORTAL_REFCOUNT {
        return Err(RetainError::Immortal);
    }
    if deallocating {
        return Err(RetainError::Deallocating);
    }
    if current >= REFCOUNT_OWNER_LIMIT {
        return Err(RetainError::Overflow);
    }
    if count == 0 {
        return Ok(current);
    }
    match current.checked_add(count) {
        Some(next) if next < REFCOUNT_OWNER_LIMIT => Ok(next),
        Some(_) | None => Err(RetainError::Overflow),
    }
}

#[inline(always)]
pub const fn live_upgrade_next(current: u32, deallocating: bool) -> Result<u32, RetainError> {
    retain_next(current, 1, deallocating)
}

#[inline(always)]
pub const fn release_transition(previous: u32) -> Option<RefCountRelease> {
    if previous == 0 || previous >= REFCOUNT_OWNER_LIMIT {
        None
    } else {
        Some(RefCountRelease { previous })
    }
}

/// Return the live baseline after adding the finalizer/weakref internal pin.
#[inline(always)]
pub const fn revival_window_baseline(previous: u32, has_stable_view_hold: bool) -> Option<u32> {
    let expected = has_stable_view_hold as u32;
    if previous == expected {
        Some(expected + 1)
    } else {
        None
    }
}

/// ABI-stable refcount storage and checked lifecycle authority. The default
/// deterministic GIL and wasm32 modes use a plain cell; explicit native
/// free-threaded mode uses the atomic Release/Acquire protocol.
///
/// The concrete target/mode representation is intentional. Do not create an
/// alternate atomic view of plain storage with `AtomicU32::from_ptr`: mixing
/// safe `Cell` access and atomic access to one word would weaken the aliasing
/// and synchronization contract this compile-time-selected type makes exact.
///
/// Raw arithmetic is deliberately not an external API:
///
/// ```compile_fail
/// use molt_codegen_abi::MoltRefCount;
/// let count = MoltRefCount::new(1);
/// let _ = count.load_relaxed();
/// let _ = count.compare_exchange_retain(1, 2);
/// count.store_release(0);
/// ```
#[repr(transparent)]
pub struct MoltRefCount(RefCountWord);

impl MoltRefCount {
    #[inline(always)]
    pub const fn new(value: u32) -> Self {
        assert!(
            value < REFCOUNT_OWNER_LIMIT || value == IMMORTAL_REFCOUNT,
            "owner count outside encoded domain"
        );
        Self(RefCountWord::new(value))
    }

    #[inline(always)]
    pub fn snapshot_owned(&self) -> u32 {
        refcount_word_owners(self.0.load(core::sync::atomic::Ordering::Relaxed))
    }

    #[inline(always)]
    pub fn snapshot_acquire(&self) -> u32 {
        refcount_word_owners(self.0.load(core::sync::atomic::Ordering::Acquire))
    }

    /// Place the count word under runtime custody before a custody flag is
    /// published. Idempotent; the immortal sentinel already carries the bit.
    #[inline(always)]
    pub fn enter_runtime_custody(&self) {
        let mut word = self.0.load(core::sync::atomic::Ordering::Relaxed);
        while word & REFCOUNT_RUNTIME_CUSTODY == 0 {
            match self.0.compare_exchange_weak(
                word,
                word | REFCOUNT_RUNTIME_CUSTODY,
                core::sync::atomic::Ordering::Release,
                core::sync::atomic::Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(observed) => word = observed,
            }
        }
    }

    /// Return a mortal count word to compiled plain custody after its last
    /// custody flag was retired. The immortal sentinel is never altered.
    #[inline(always)]
    pub fn leave_runtime_custody(&self) {
        let mut word = self.0.load(core::sync::atomic::Ordering::Relaxed);
        while word != IMMORTAL_REFCOUNT && word & REFCOUNT_RUNTIME_CUSTODY != 0 {
            match self.0.compare_exchange_weak(
                word,
                word & REFCOUNT_OWNER_MASK,
                core::sync::atomic::Ordering::Release,
                core::sync::atomic::Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(observed) => word = observed,
            }
        }
    }

    #[inline(always)]
    pub fn has_runtime_custody(&self) -> bool {
        self.0.load(core::sync::atomic::Ordering::Relaxed) & REFCOUNT_RUNTIME_CUSTODY != 0
    }

    /// Retain an already-owned live object. Retention does not publish payload.
    #[inline(always)]
    pub fn retain_owned<F>(&self, count: u32, is_deallocating: F) -> Result<u32, RetainError>
    where
        F: Fn() -> bool,
    {
        let mut word = self.0.load(core::sync::atomic::Ordering::Relaxed);
        loop {
            let current = refcount_word_owners(word);
            let next = retain_next(current, count, is_deallocating())?;
            if next == current {
                return Ok(current);
            }
            match self.0.compare_exchange_weak(
                word,
                refcount_word_with_owners(word, next),
                core::sync::atomic::Ordering::Relaxed,
                core::sync::atomic::Ordering::Relaxed,
            ) {
                Ok(_) => return Ok(current),
                Err(observed) => word = observed,
            }
        }
    }

    /// Upgrade non-owning custody only after observing initialization.
    #[inline(always)]
    pub fn try_retain_live<F>(&self, is_deallocating: F) -> bool
    where
        F: Fn() -> bool,
    {
        self.try_retain_live_previous(is_deallocating).is_some()
    }

    /// Upgrade non-owning custody and return the linearized prior owner count.
    /// Consumers that mirror ownership into a sidecar use this exact transition
    /// value to update the sidecar in the same outer transaction.
    #[inline(always)]
    pub fn try_retain_live_previous<F>(&self, is_deallocating: F) -> Option<u32>
    where
        F: Fn() -> bool,
    {
        let mut word = self.0.load(core::sync::atomic::Ordering::Acquire);
        loop {
            let current = refcount_word_owners(word);
            let Ok(next) = live_upgrade_next(current, is_deallocating()) else {
                return None;
            };
            match self.0.compare_exchange_weak(
                word,
                refcount_word_with_owners(word, next),
                core::sync::atomic::Ordering::Acquire,
                core::sync::atomic::Ordering::Relaxed,
            ) {
                Ok(_) => return Some(current),
                Err(observed) => word = observed,
            }
        }
    }

    /// Standard release sequence: only the terminal edge pays the acquire fence.
    #[inline(always)]
    pub fn release_owned(&self) -> Result<RefCountRelease, u32> {
        let mut word = self.0.load(core::sync::atomic::Ordering::Relaxed);
        loop {
            let current = refcount_word_owners(word);
            let Some(transition) = release_transition(current) else {
                return Err(current);
            };
            match self.0.compare_exchange_weak(
                word,
                refcount_word_with_owners(word, transition.next()),
                core::sync::atomic::Ordering::Release,
                core::sync::atomic::Ordering::Relaxed,
            ) {
                Ok(_) => {
                    if transition.reached_zero() {
                        RefCountWord::acquire_fence();
                    }
                    return Ok(transition);
                }
                Err(observed) => word = observed,
            }
        }
    }

    /// Open the sole finalizer/weakref revival window.
    #[inline(always)]
    pub fn open_revival_window(
        &self,
        has_stable_view_hold: bool,
    ) -> Result<RefCountRevivalWindow<'_>, u32> {
        let expected = u32::from(has_stable_view_hold);
        let Some(baseline) = revival_window_baseline(expected, has_stable_view_hold) else {
            unreachable!("constructed revival baseline must be legal");
        };
        let mut word = self.0.load(core::sync::atomic::Ordering::Relaxed);
        loop {
            if refcount_word_owners(word) != expected {
                return Err(refcount_word_owners(word));
            }
            match self.0.compare_exchange_weak(
                word,
                refcount_word_with_owners(word, baseline),
                core::sync::atomic::Ordering::Relaxed,
                core::sync::atomic::Ordering::Relaxed,
            ) {
                Ok(_) => {
                    return Ok(RefCountRevivalWindow {
                        ref_count: self,
                        baseline,
                    });
                }
                Err(observed) => word = observed,
            }
        }
    }

    /// Close a previously opened window while preserving any owners created by
    /// legitimate resurrection. The unforgeable token supplies the minimum
    /// legal baseline; counts below it are rejected without mutation.
    #[inline(always)]
    fn close_revival_window(&self, baseline: u32) -> Result<u32, u32> {
        let mut word = self.0.load(core::sync::atomic::Ordering::Relaxed);
        loop {
            let current = refcount_word_owners(word);
            if current < baseline || current == IMMORTAL_REFCOUNT {
                return Err(current);
            }
            match self.0.compare_exchange_weak(
                word,
                refcount_word_with_owners(word, current - 1),
                core::sync::atomic::Ordering::AcqRel,
                core::sync::atomic::Ordering::Relaxed,
            ) {
                Ok(_) => return Ok(current),
                Err(observed) => word = observed,
            }
        }
    }

    /// Set immortal custody while the caller has exclusive lifecycle authority.
    ///
    /// # Safety
    /// No ordinary owner may concurrently retain or release this object.
    #[inline(always)]
    pub unsafe fn make_immortal_exclusive(&self) {
        self.0
            .store(IMMORTAL_REFCOUNT, core::sync::atomic::Ordering::Release);
    }

    /// Restore one shutdown owner while the caller has exclusive lifecycle authority.
    ///
    /// # Safety
    /// This is valid only during runtime shutdown after all concurrent owners stop.
    #[inline(always)]
    pub unsafe fn make_mortal_for_shutdown_exclusive(&self) {
        if self.snapshot_acquire() == IMMORTAL_REFCOUNT {
            // The immortal flag is still published; its retirement through
            // the header flag authority returns the word to plain custody.
            self.0.store(
                1 | REFCOUNT_RUNTIME_CUSTODY,
                core::sync::atomic::Ordering::Release,
            );
        }
    }

    /// Restore the bridge's sole stable-view hold under exclusive bridge custody.
    ///
    /// # Safety
    /// The bridge must prove the object has no ordinary owners or concurrent retainers.
    #[inline(always)]
    pub unsafe fn restore_stable_view_hold_exclusive(&self) {
        let word = self.0.load(core::sync::atomic::Ordering::Relaxed);
        self.0.store(
            refcount_word_with_owners(word, 1),
            core::sync::atomic::Ordering::Release,
        );
    }

    /// Retire the bridge's sole stable-view hold under exclusive bridge custody.
    ///
    /// # Safety
    /// The bridge must prove the stable hold is the only remaining owner.
    #[inline(always)]
    pub unsafe fn retire_stable_view_hold_exclusive(&self) {
        let word = self.0.load(core::sync::atomic::Ordering::Relaxed);
        self.0.store(
            refcount_word_with_owners(word, 0),
            core::sync::atomic::Ordering::Release,
        );
    }
}

const _: () = {
    assert!(core::mem::size_of::<MoltRefCount>() == core::mem::size_of::<u32>());
    assert!(core::mem::align_of::<MoltRefCount>() == core::mem::align_of::<u32>());
};

pub const CLASS_POLICY_WORD_OFFSET: i32 = 8 * 8;
pub const CLASS_POLICY_INSTANCE_KIND_SHIFT: u32 = 32;

pub const JIT_TYPE_ID_LIST_BOOL: i64 = TYPE_ID_LIST_BOOL as i64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NanBoxConsts {
    pub qnan_tag_mask: i64,
    pub qnan_tag_int: i64,
    pub qnan_tag_ptr: i64,
    pub int_shift: i64,
    pub pointer_mask: i64,
    pub qnan_tag_bool: i64,
    pub int_width: i64,
    pub shift_48: i64,
    pub special_base: i64,
    pub special_limit: i64,
    pub int_tag_16: i64,
    pub int_mask: i64,
}

impl NanBoxConsts {
    pub const fn new() -> Self {
        Self {
            qnan_tag_mask: QNAN_TAG_MASK_I64,
            qnan_tag_int: QNAN_TAG_INT_I64,
            qnan_tag_ptr: QNAN_TAG_PTR_I64,
            int_shift: INT_SHIFT,
            pointer_mask: POINTER_MASK as i64,
            qnan_tag_bool: QNAN_TAG_BOOL_I64,
            int_width: INT_WIDTH as i64,
            shift_48: TAG_FIELD_SHIFT,
            special_base: SPECIAL_TAG_BASE,
            special_limit: SPECIAL_TAG_LIMIT,
            int_tag_16: ((QNAN | TAG_INT) >> 48) as i64,
            int_mask: INT_MASK as i64,
        }
    }
}

impl Default for NanBoxConsts {
    fn default() -> Self {
        Self::new()
    }
}

pub fn box_int_bits(val: i64) -> i64 {
    let masked = (val as u64) & INT_MASK;
    (QNAN | TAG_INT | masked) as i64
}

/// The default NaN: what `float('nan')` and ARM arithmetic produce.
pub const DEFAULT_NAN_BITS: u64 = 0x7ff8_0000_0000_0000;

/// The sign bit of a double.
pub const FLOAT_SIGN_BIT: u64 = 1u64 << 63;

/// The inline word for `value`, or `None` when it needs a heap float (runtime
/// spec 2.1.1, HF-833): a double is inline, as its exact bits, unless it is a
/// NaN whose tag field (bits 48-50) is set. Quieting sets bit 51 only, so
/// arithmetic on an inline NaN stays inline and compiled code boxes by
/// identity. The NaN test is the float compare `value != value`: with the tag
/// test it costs `fcmp; and; ccmp; b`, what the old canonicalizing select did,
/// with no constant register.
#[inline(always)]
pub const fn float_inline_word(value: f64) -> Option<u64> {
    let bits = value.to_bits();
    if !value.is_nan() || bits & TAG_MASK == 0 {
        Some(bits)
    } else {
        None
    }
}

/// The allocation-free box of a float, for `MoltObject::from_float`, which
/// has no runtime token to allocate with: its bits, except that a heap NaN
/// (tag field set) becomes the default NaN with its sign. Every site that can
/// see one boxes through the runtime's `float_result_bits` (HF-833).
pub const fn box_float_bits(val: f64) -> i64 {
    match float_inline_word(val) {
        Some(word) => word as i64,
        None => (DEFAULT_NAN_BITS | (val.to_bits() & FLOAT_SIGN_BIT)) as i64,
    }
}

pub const fn box_bool_bits(val: i64) -> i64 {
    let bit = if val != 0 { 1u64 } else { 0u64 };
    (QNAN | TAG_BOOL | bit) as i64
}

pub const fn box_none_bits() -> i64 {
    QNAN_TAG_NONE_I64
}

pub const fn box_pending_bits() -> i64 {
    QNAN_TAG_PENDING_I64
}

/// Box an admitted unsigned 48-bit user address. Reject wider addresses before
/// truncation can alias another object; this invariant applies in every profile.
#[inline(always)]
pub const fn box_ptr_bits(addr: u64) -> i64 {
    assert!(
        addr <= POINTER_MASK,
        "Molt pointer exceeds the unsigned 48-bit address ABI"
    );
    (QNAN | TAG_PTR | addr) as i64
}

pub const fn pending_bits() -> i64 {
    box_pending_bits()
}

/// CPython's NULL in a loaded method pair (`LOAD_ATTR` in method form): the
/// `self_or_null` word when the attribute is not a plain function on the
/// receiver's type. The pending marker never denotes a Python value, and
/// reference counting ignores every non-pointer word, so releasing it is a
/// no-op on every target.
pub const fn loaded_method_null_bits() -> i64 {
    box_pending_bits()
}

pub const fn fits_inline_int(val: i64) -> bool {
    val >= INT_MIN_INLINE && val <= INT_MAX_INLINE
}

pub const fn tag_bits(bits: u64) -> u64 {
    bits & (QNAN | TAG_MASK)
}

pub const fn ptr_payload_bits(bits: u64) -> u64 {
    bits & POINTER_MASK
}

pub const fn unbox_inline_int_bits(bits: u64) -> i64 {
    let val = bits & INT_MASK;
    if (val & INT_SIGN_BIT) != 0 {
        (val as i64) | !(INT_MASK as i64)
    } else {
        val as i64
    }
}

pub const fn unbox_bool_bits(bits: u64) -> i64 {
    (bits & 1) as i64
}

pub fn unbox_int_or_bool_bits(bits: u64) -> Option<i64> {
    if is_int_bits(bits) {
        Some(unbox_inline_int_bits(bits))
    } else if is_bool_bits(bits) {
        Some(unbox_bool_bits(bits))
    } else {
        None
    }
}

/// The first word that is a tag (`QNAN | 1 << TAG_FIELD_SHIFT`), sign clear.
pub const FIRST_TAG_BOUNDARY: u64 = QNAN | (1u64 << 48);
/// `FIRST_TAG_BOUNDARY` without its (clear) sign bit, shifted left by one: the
/// float test's right operand. Its low 49 bits are zero.
pub const SHIFTED_FIRST_TAG_BOUNDARY: u64 = FIRST_TAG_BOUNDARY << 1;

/// True iff `bits` is a float (runtime spec 2.1.1): a tag boundary, as
/// SpiderMonkey's punboxing uses. Tags are `QNAN | tag << 48`, tag 1-5, sign
/// clear; every other word, a quiet NaN with tag field 0 included, is a
/// float as its own bits.
///
/// The shift drops the sign; since `SHIFTED_FIRST_TAG_BOUNDARY`'s low 49 bits
/// are zero, the compare reads only the exponent and the tag field, so this is
/// `bits & 0x7fff_0000_0000_0000 < FIRST_TAG_BOUNDARY` (the Lean model's
/// `IsFloat`, proven equal in `NanBoxCorrect.isFloat_iff_shifted`). It is the shift
/// form because AArch64 folds the shift into its compare (`cmp c, x, lsl #1`):
/// one instruction and one constant register, as the old `bics` test.
pub const fn is_float_bits(bits: u64) -> bool {
    bits << 1 < SHIFTED_FIRST_TAG_BOUNDARY
}

pub const fn is_int_bits(bits: u64) -> bool {
    tag_bits(bits) == QNAN_TAG_INT_I64 as u64
}

pub const fn is_bool_bits(bits: u64) -> bool {
    tag_bits(bits) == QNAN_TAG_BOOL_I64 as u64
}

pub const fn is_none_bits(bits: u64) -> bool {
    tag_bits(bits) == QNAN_TAG_NONE_I64 as u64
}

pub const fn is_pending_bits(bits: u64) -> bool {
    tag_bits(bits) == QNAN_TAG_PENDING_I64 as u64
}

pub const fn is_ptr_bits(bits: u64) -> bool {
    tag_bits(bits) == QNAN_TAG_PTR_I64 as u64
}

pub const fn is_special_bits(bits: u64) -> bool {
    let tag16 = (bits >> TAG_FIELD_SHIFT) as i64;
    let adjusted = tag16 - SPECIAL_TAG_BASE;
    adjusted >= 0 && adjusted < SPECIAL_TAG_LIMIT
}

pub fn stable_ic_site_id(func_name: &str, op_idx: usize, lane: &str) -> i64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    #[inline]
    fn write_bytes(hash: &mut u64, bytes: &[u8]) {
        const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
        for b in bytes {
            *hash ^= u64::from(*b);
            *hash = hash.wrapping_mul(FNV_PRIME);
        }
    }
    let mut hash = FNV_OFFSET;
    write_bytes(&mut hash, b"molt.ic.site.v2");
    write_bytes(&mut hash, &(func_name.len() as u64).to_le_bytes());
    write_bytes(&mut hash, func_name.as_bytes());
    write_bytes(&mut hash, &(lane.len() as u64).to_le_bytes());
    write_bytes(&mut hash, lane.as_bytes());
    write_bytes(&mut hash, &(op_idx as u64).to_le_bytes());
    (hash & ((1u64 << 46) - 1)).max(1) as i64
}

const fn current_os() -> OperatingSystem {
    #[cfg(target_os = "windows")]
    {
        return OperatingSystem::Windows;
    }
    #[cfg(target_os = "macos")]
    {
        return OperatingSystem::Macos;
    }
    #[cfg(target_os = "linux")]
    {
        return OperatingSystem::Linux;
    }
    #[cfg(target_family = "wasm")]
    {
        return OperatingSystem::Wasm;
    }
    #[allow(unreachable_code)]
    OperatingSystem::Unknown
}

const fn current_arch() -> Architecture {
    #[cfg(target_arch = "x86_64")]
    {
        return Architecture::X86_64;
    }
    #[cfg(target_arch = "aarch64")]
    {
        return Architecture::Aarch64;
    }
    #[cfg(target_arch = "wasm32")]
    {
        return Architecture::Wasm32;
    }
    #[cfg(target_arch = "wasm64")]
    {
        return Architecture::Wasm64;
    }
    #[allow(unreachable_code)]
    Architecture::Unknown
}

const fn current_pointer_width() -> PointerWidth {
    #[cfg(target_pointer_width = "64")]
    {
        return PointerWidth::Bits64;
    }
    #[cfg(target_pointer_width = "32")]
    {
        return PointerWidth::Bits32;
    }
    #[allow(unreachable_code)]
    PointerWidth::Unknown
}

const fn current_endianness() -> Endianness {
    #[cfg(target_endian = "little")]
    {
        return Endianness::Little;
    }
    #[cfg(target_endian = "big")]
    {
        return Endianness::Big;
    }
    #[allow(unreachable_code)]
    Endianness::Little
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nanbox_constants_are_coherent() {
        assert_eq!(POINTER_MASK, 0x0000_FFFF_FFFF_FFFF);
        assert_eq!(INT_MASK, (1u64 << 47) - 1);
        assert_eq!(INT_MIN_INLINE, -(1_i64 << 46));
        assert_eq!(INT_MAX_INLINE, (1_i64 << 46) - 1);
        assert_eq!(INLINE_INT_BIAS, 1_i64 << 46);
        assert_eq!(INLINE_INT_LIMIT, 1_i64 << 47);
        assert_eq!(QNAN_TAG_INT_I64, (QNAN | TAG_INT) as i64);
        assert_eq!(NanBoxConsts::new().int_mask, INT_MASK as i64);
    }

    #[test]
    fn header_fields_match_the_packed_header_contract() {
        assert_eq!(core::mem::size_of::<MoltFlags>(), 4);
        assert_eq!(core::mem::align_of::<MoltFlags>(), 4);
        assert_eq!(core::mem::size_of::<MoltRefCount>(), 4);
        assert_eq!(core::mem::align_of::<MoltRefCount>(), 4);
        assert_eq!(MOLT_FLAGS_ATOMIC, cfg!(not(target_arch = "wasm32")));
        assert_eq!(
            MOLT_REFCOUNT_ATOMIC,
            cfg!(all(not(target_arch = "wasm32"), feature = "free-threaded"))
        );
        assert_eq!(HEADER_TYPE_ID_OFFSET, -HEADER_SIZE_BYTES);
        assert_eq!(HEADER_REFCOUNT_OFFSET, -(HEADER_SIZE_BYTES - 4));
        assert_eq!(HEADER_FLAGS_OFFSET, -(HEADER_SIZE_BYTES - 8));
        assert_eq!(HEADER_AUX_KIND_OFFSET, -(HEADER_SIZE_BYTES - 14));
        assert_eq!(HEADER_AUX_OFFSET, -(HEADER_SIZE_BYTES - 16));
        assert_eq!(HEADER_CLASS_WORD_BORROWED & HEADER_CLASS_WORD_TAG_MASK, 1);
        assert_eq!(HEADER_CLASS_WORD_BITS_MASK & HEADER_CLASS_WORD_TAG_MASK, 0);
        assert_eq!(
            [
                HEADER_AUX_KIND_NONE,
                HEADER_AUX_KIND_CLASS_INLINE,
                HEADER_AUX_KIND_STATE_INLINE,
                HEADER_AUX_KIND_SIDECAR,
            ],
            [0, 1, 2, 3]
        );
    }

    #[test]
    fn pointer_boxing_admits_all_unsigned_payload_bits_without_truncation() {
        for (address, wire) in [
            (0x0000_0000_0000_0000, 0x7ffc_0000_0000_0000),
            (0x0000_7fff_ffff_ffff, 0x7ffc_7fff_ffff_ffff),
            (0x0000_8000_0000_0000, 0x7ffc_8000_0000_0000),
            (0x0000_fa89_0c6a_ca20, 0x7ffc_fa89_0c6a_ca20),
            (0x0000_ffff_ffff_ffff, 0x7ffc_ffff_ffff_ffff),
        ] {
            assert_eq!(box_ptr_bits(address) as u64, wire);
            assert_eq!(ptr_payload_bits(wire), address);
        }
        for address in [0x0001_0000_0000_0000, 0xffff_8000_0000_0000, u64::MAX] {
            assert!(std::panic::catch_unwind(|| box_ptr_bits(address)).is_err());
        }
    }

    #[test]
    fn every_generated_object_fact_is_fingerprint_significant() {
        let canonical = GENERATED_OBJECT_ABI_FACTS.words();
        assert_eq!(
            fingerprint_words(canonical),
            GENERATED_OBJECT_ABI_FINGERPRINT_V21
        );
        for index in 0..canonical.len() {
            let mut changed = canonical;
            changed[index] ^= 1;
            assert_ne!(
                fingerprint_words(changed),
                GENERATED_OBJECT_ABI_FINGERPRINT_V21,
                "generated-object ABI word {index} is not fingerprinted"
            );
        }
    }

    #[test]
    fn generated_object_link_symbols_embed_fingerprint_and_revision() {
        let fingerprint = std::format!("{:016x}", GENERATED_OBJECT_ABI_FINGERPRINT_V21);
        for symbol in [
            GENERATED_OBJECT_ABI_GIL_SYMBOL,
            GENERATED_OBJECT_ABI_FREE_THREADED_SYMBOL,
        ] {
            assert!(symbol.contains(&fingerprint), "{symbol}");
            assert!(symbol.ends_with("_v21"), "{symbol}");
        }
    }

    #[test]
    fn every_frame_binding_fact_changes_its_abi_word() {
        // Each hardcoded frame fact owns one byte of the fingerprinted word;
        // the kinds share bytes as nibbles.
        assert_eq!(frame_binding_abi_word(), 0x8110_5321_0800_1002);
        assert_eq!(
            GENERATED_OBJECT_ABI_FACTS.words()[56],
            frame_binding_abi_word()
        );
    }

    #[test]
    fn entry_custody_encodes_exactly_the_uniform_shapes() {
        use super::EntryCustodyError::{ClosureAdopted, Length, Mixed, Signature};
        // All borrowed: the absent vector, or every flag clear.
        assert_eq!(function_entry_custody(false, 2, 2, &[]), Ok(0));
        assert_eq!(function_entry_custody(false, 2, 2, &[false, false]), Ok(0));
        // Every Python parameter adopted, behind a borrowed closure transport.
        assert_eq!(
            function_entry_custody(false, 2, 2, &[true, true]),
            Ok(ENTRY_CUSTODY_ADOPTS)
        );
        assert_eq!(
            function_entry_custody(true, 2, 3, &[false, true, true]),
            Ok(ENTRY_CUSTODY_ADOPTS)
        );
        // Shapes the one-bit runtime word cannot represent.
        assert_eq!(
            function_entry_custody(false, 2, 2, &[true, false]),
            Err(Mixed)
        );
        assert_eq!(
            function_entry_custody(true, 1, 2, &[true, true]),
            Err(ClosureAdopted)
        );
        assert_eq!(function_entry_custody(false, 2, 2, &[true]), Err(Length));
        assert_eq!(function_entry_custody(true, 2, 2, &[]), Err(Signature));
        assert_eq!(function_entry_custody(false, 1, 2, &[]), Err(Signature));
    }

    #[test]
    fn refcount_authority_preserves_checked_roundtrips() {
        let counter = MoltRefCount::new(7);
        assert_eq!(counter.retain_owned(3, || false), Ok(7));
        assert_eq!(
            counter.release_owned().map(RefCountRelease::previous),
            Ok(10)
        );
        assert_eq!(counter.snapshot_owned(), 9);
        assert!(counter.try_retain_live(|| false));
        assert_eq!(counter.snapshot_acquire(), 10);
        assert_eq!(counter.try_retain_live_previous(|| false), Some(10));
        assert_eq!(counter.snapshot_acquire(), 11);
    }

    #[test]
    fn rejected_refcount_transitions_preserve_the_exact_state() {
        for invalid in [0, IMMORTAL_REFCOUNT] {
            let counter = MoltRefCount::new(invalid);
            assert_eq!(counter.release_owned(), Err(invalid));
            assert_eq!(counter.snapshot_owned(), invalid);
        }

        for (current, has_stable_view_hold) in [(1, false), (0, true), (7, false), (7, true)] {
            let counter = MoltRefCount::new(current);
            assert!(matches!(
                counter.open_revival_window(has_stable_view_hold),
                Err(actual) if actual == current
            ));
            assert_eq!(counter.snapshot_owned(), current);
        }

        let counter = MoltRefCount::new(1);
        let window = counter
            .open_revival_window(true)
            .expect("stable-view baseline opens");
        assert_eq!(
            counter.release_owned().map(RefCountRelease::previous),
            Ok(2)
        );
        assert_eq!(window.close(), Err(1));
        assert_eq!(counter.snapshot_owned(), 1);
    }

    #[test]
    fn reserved_owner_counts_cannot_be_retained_or_released() {
        for owners in [REFCOUNT_OWNER_LIMIT, REFCOUNT_OWNER_LIMIT + 1, u32::MAX - 1] {
            assert_eq!(retain_next(owners, 0, false), Err(RetainError::Overflow));
            assert_eq!(retain_next(owners, 1, false), Err(RetainError::Overflow));
            assert_eq!(release_transition(owners), None);
        }
    }

    #[test]
    #[should_panic(expected = "owner count outside encoded domain")]
    fn count_construction_cannot_smuggle_custody_as_owners() {
        let _ = MoltRefCount::new(REFCOUNT_RUNTIME_CUSTODY | 1);
    }

    #[test]
    fn runtime_custody_bit_is_preserved_and_invisible_to_owner_counts() {
        let counter = MoltRefCount::new(7);
        counter.enter_runtime_custody();
        assert!(counter.has_runtime_custody());
        assert_eq!(counter.snapshot_owned(), 7);
        assert_eq!(counter.retain_owned(3, || false), Ok(7));
        assert_eq!(
            counter.release_owned().map(RefCountRelease::previous),
            Ok(10)
        );
        assert_eq!(counter.try_retain_live_previous(|| false), Some(9));
        assert!(counter.has_runtime_custody());
        assert_eq!(counter.snapshot_acquire(), 10);
        counter.leave_runtime_custody();
        assert!(!counter.has_runtime_custody());
        assert_eq!(counter.snapshot_owned(), 10);

        let terminal = MoltRefCount::new(1);
        terminal.enter_runtime_custody();
        let release = terminal.release_owned().expect("terminal release");
        assert!(release.reached_zero());
        assert_eq!(terminal.snapshot_owned(), 0);
        assert!(terminal.has_runtime_custody());
        let window = terminal
            .open_revival_window(false)
            .expect("custody does not change the revival baseline");
        assert_eq!(window.close(), Ok(1));
        assert!(terminal.has_runtime_custody());

        let view = MoltRefCount::new(5);
        view.enter_runtime_custody();
        unsafe { view.restore_stable_view_hold_exclusive() };
        assert_eq!(view.snapshot_owned(), 1);
        assert!(view.has_runtime_custody());
        unsafe { view.retire_stable_view_hold_exclusive() };
        assert_eq!(view.snapshot_owned(), 0);
        assert!(view.has_runtime_custody());

        let immortal = MoltRefCount::new(1);
        unsafe { immortal.make_immortal_exclusive() };
        immortal.leave_runtime_custody();
        assert_eq!(immortal.snapshot_owned(), IMMORTAL_REFCOUNT);
        assert!(immortal.has_runtime_custody());
        unsafe { immortal.make_mortal_for_shutdown_exclusive() };
        assert_eq!(immortal.snapshot_owned(), 1);
        assert!(immortal.has_runtime_custody());

        // A mortal word with custody never spells the immortal sentinel.
        let edge = MoltRefCount::new(REFCOUNT_OWNER_LIMIT - 1);
        edge.enter_runtime_custody();
        assert_eq!(edge.retain_owned(1, || false), Err(RetainError::Overflow));
        assert_eq!(edge.snapshot_owned(), REFCOUNT_OWNER_LIMIT - 1);
    }

    #[test]
    fn revival_close_accepts_only_its_exact_open_baseline() {
        let ordinary = MoltRefCount::new(0);
        let ordinary_window = ordinary
            .open_revival_window(false)
            .expect("ordinary baseline opens");
        assert_eq!(ordinary_window.baseline(), 1);
        assert_eq!(ordinary.retain_owned(3, || false), Ok(1));
        assert_eq!(ordinary_window.close(), Ok(4));
        assert_eq!(ordinary.snapshot_owned(), 3);

        let stable_view = MoltRefCount::new(1);
        let stable_window = stable_view
            .open_revival_window(true)
            .expect("stable-view baseline opens");
        assert_eq!(stable_window.baseline(), 2);
        assert_eq!(stable_window.close(), Ok(2));
        assert_eq!(stable_view.snapshot_owned(), 1);

        let promoted = MoltRefCount::new(0);
        let mut promoted_window = promoted
            .open_revival_window(false)
            .expect("ordinary baseline opens");
        assert_eq!(promoted.retain_owned(1, || false), Ok(1));
        assert_eq!(promoted_window.record_stable_view_hold(), Ok(2));
        assert_eq!(promoted_window.record_stable_view_hold(), Err(2));
        assert_eq!(promoted_window.close(), Ok(2));
        assert_eq!(promoted.snapshot_owned(), 1);
    }

    #[test]
    fn molt_flags_primitives_preserve_disjoint_bits() {
        use core::sync::atomic::Ordering;

        let flags = MoltFlags::new(HEADER_FLAG_HAS_PTRS);
        assert_eq!(
            flags.fetch_or(HEADER_FLAG_IMMORTAL, Ordering::AcqRel),
            HEADER_FLAG_HAS_PTRS
        );
        assert_eq!(
            flags.fetch_and(!HEADER_FLAG_HAS_PTRS, Ordering::AcqRel),
            HEADER_FLAG_HAS_PTRS | HEADER_FLAG_IMMORTAL
        );
        assert_eq!(flags.load(Ordering::Acquire), HEADER_FLAG_IMMORTAL);
    }

    #[test]
    fn explicit_ordering_classes_preserve_the_same_word_transition() {
        use core::sync::atomic::Ordering;

        let relaxed = MoltFlags::new(HEADER_FLAG_HAS_PTRS);
        let synchronized = MoltFlags::new(HEADER_FLAG_HAS_PTRS);
        assert_eq!(
            relaxed.update_relaxed(HEADER_FLAG_IMMORTAL, HEADER_FLAG_HAS_PTRS),
            HEADER_FLAG_HAS_PTRS
        );
        assert_eq!(
            synchronized.update_synchronized(HEADER_FLAG_IMMORTAL, HEADER_FLAG_HAS_PTRS),
            HEADER_FLAG_HAS_PTRS
        );
        assert_eq!(relaxed.load(Ordering::Relaxed), HEADER_FLAG_IMMORTAL);
        assert_eq!(synchronized.load(Ordering::Acquire), HEADER_FLAG_IMMORTAL);
    }

    #[test]
    fn two_phase_publication_is_explicit() {
        let flags = MoltFlags::new_unpublished(HEADER_FLAG_HAS_PTRS);
        assert!(!flags.is_published());
        flags.publish_initialized();
        assert!(flags.is_published());
        assert_ne!(
            flags.load(core::sync::atomic::Ordering::Acquire) & HEADER_FLAG_HAS_PTRS,
            0
        );
    }

    #[test]
    fn box_int_uses_inline_int_payload_width() {
        assert_eq!(box_int_bits(-1), (QNAN | TAG_INT | INT_MASK) as i64);
        assert_ne!(box_int_bits(-1), (QNAN | TAG_INT | POINTER_MASK) as i64);
        assert_eq!(
            unbox_inline_int_bits(box_int_bits(-1) as u64),
            -1,
            "signed 47-bit payload must round-trip"
        );
        assert!(fits_inline_int(INT_MIN_INLINE));
        assert!(fits_inline_int(INT_MAX_INLINE));
        assert!(!fits_inline_int(INT_MIN_INLINE - 1));
        assert!(!fits_inline_int(INT_MAX_INLINE + 1));
    }

    #[test]
    fn tag_predicates_decode_shared_bits() {
        assert!(is_int_bits(box_int_bits(42) as u64));
        assert!(is_bool_bits(box_bool_bits(1) as u64));
        assert!(is_none_bits(box_none_bits() as u64));
        assert!(is_pending_bits(box_pending_bits() as u64));
        assert_eq!(unbox_int_or_bool_bits(box_bool_bits(1) as u64), Some(1));
        assert!(is_float_bits(1.25f64.to_bits()));
        assert!(!is_float_bits(box_int_bits(0) as u64));
    }

    #[test]
    fn stable_site_id_is_deterministic_nonzero_and_inline() {
        let a = stable_ic_site_id("f", 12, "call_guarded");
        let b = stable_ic_site_id("f", 12, "call_guarded");
        let c = stable_ic_site_id("f", 12, "call_method");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!((1..=INT_MAX_INLINE).contains(&a));
    }

    #[test]
    fn stable_site_id_length_prefixes_domains() {
        assert_ne!(
            stable_ic_site_id("ab", 7, "c"),
            stable_ic_site_id("a", 7, "bc"),
            "function and lane boundaries must not admit concatenation collisions"
        );
    }

    #[test]
    fn host_platform_is_explicit() {
        assert_ne!(HOST_PLATFORM.pointer_width, PointerWidth::Unknown);
        assert_ne!(HOST_PLATFORM.arch, Architecture::Unknown);
    }
}
