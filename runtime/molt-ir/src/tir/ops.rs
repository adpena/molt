use super::names::{TirNameId, TirNameInterner, TirNameRemap};
use super::op_flags::{TirOpFlag, TirOpFlags};
use super::op_kinds_generated::{ExceptionEdgeKind, ProofKind};
use super::op_routing::{MethodSiteId, OpRouting};

use super::types::TirType;
use super::values::ValueId;
use crate::ir::ParameterCustody;

/// A container an op builds fresh from its operands
/// ([`TirOp::fresh_container`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreshContainer<'a> {
    /// A tuple of these items, in order.
    Tuple(&'a [ValueId]),
    /// A dict of these alternating keys and values, in insertion order.
    Dict(&'a [ValueId]),
    /// A set of these members.
    Set(&'a [ValueId]),
}

/// Dialect namespace for operations (MLIR-style).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
pub enum Dialect {
    /// Core Molt operations (arithmetic, memory, call, etc.).
    Molt,
    /// Structured control flow (if/for/while with regions).
    Scf,
    /// GPU offload operations (future).
    Gpu,
    /// Parallel execution (future).
    Par,
    /// SIMD vectorisation (future).
    Simd,
}

/// Operation code within a dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
pub enum OpCode {
    /// Publish the code-table location observed by callbacks and exceptions.
    FrameSetLocation,
    /// Address of a zero-initialized identity word owned by a spliced activation.
    SplicedFrameSlot,
    /// Whether an observer has materialized the activation's frame.
    SplicedFrameObserved,
    // Arithmetic
    Add,
    Sub,
    Mul,
    /// Signed 64-bit add with hardware-exact overflow detection.
    ///
    /// Operands: `[lhs: I64, rhs: I64]` — both raw i64 carriers.
    /// Two results: `results[0]` = the wrapping i64 sum, `results[1]` = the
    /// overflow flag (Bool, true iff the signed addition overflowed i64).
    ///
    /// CONTRACT (soundness-critical): when `results[1]` is true,
    /// `results[0]` holds the mathematically WRAPPED value and MUST NOT be
    /// observed as a Python int — feeding it to `molt_int_from_i64` would
    /// produce a wrong BigInt. Consumers (the `overflow_peel` dual-loop
    /// transform) branch on `results[1]` and seed the boxed continuation
    /// from the PRE-add operands, never from the wrapped sum.
    ///
    /// Lowering: native = Cranelift `sadd_overflow`; LLVM =
    /// `llvm.sadd.with.overflow.i64`; WASM = raw `i64.add` + the sign-bit
    /// identity `((lhs ^ sum) & (rhs ^ sum)) < 0`.
    ///
    /// Deliberately NOT classified pure-movable/CSE-safe in the effects
    /// oracle: a 2-result op must not be value-numbered or hoisted until the
    /// multi-result handling of GVN/LICM is separately verified.
    CheckedAdd,
    /// Signed 64-bit multiply with hardware-exact overflow detection.
    ///
    /// Operands: `[lhs: I64, rhs: I64]` — both raw i64 carriers.
    /// Two results: `results[0]` = the wrapping i64 product, `results[1]` = the
    /// overflow flag (Bool, true iff the signed multiplication overflowed i64).
    ///
    /// CONTRACT (soundness-critical): when `results[1]` is true,
    /// `results[0]` holds the mathematically WRAPPED value and MUST NOT be
    /// observed as a Python int — feeding it to `molt_int_from_i64` would
    /// produce a wrong BigInt. Consumers (the `overflow_peel` dual-loop
    /// transform) branch on `results[1]` and seed the boxed continuation
    /// from the PRE-multiply operands, never from the wrapped product.
    ///
    /// Lowering: native = `imul` + the `smulhi`/`sshr` sign-extension identity
    /// (Cranelift 0.131 has NO `smul_overflow`, unlike `sadd_overflow`); the
    /// product overflows i64 iff the high 64 bits differ from the arithmetic
    /// shift of the low 64 bits (`hi != lo >> 63`) — a FULL 64-bit-exact flag,
    /// never a 47-bit `fits_inline` test. LLVM = `llvm.smul.with.overflow.i64`.
    /// WASM = boxed-lane-only v1 (no raw 64x64->128 overflow helper yet, a
    /// documented target limitation).
    ///
    /// Deliberately NOT classified pure-movable/CSE-safe in the effects
    /// oracle: a 2-result op must not be value-numbered or hoisted until the
    /// multi-result handling of GVN/LICM is separately verified.
    CheckedMul,
    // In-place arithmetic (must roundtrip as inplace_* to preserve semantics)
    InplaceAdd,
    InplaceSub,
    InplaceMul,
    Div,
    FloorDiv,
    Mod,
    Pow,
    Neg,
    Pos,
    // Comparison
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Is,
    IsNot,
    In,
    NotIn,
    // Bitwise
    BitAnd,
    BitOr,
    BitXor,
    BitNot,
    Shl,
    Shr,
    // Boolean
    And,
    Or,
    Not,
    Bool,
    // Memory
    Alloc,
    StackAlloc,
    /// Allocate a vanilla user-class instance with `class_ref` operand.
    /// Lowers to `molt_object_new_bound(class_bits)`.  The frontend's
    /// class-instantiation fold emits this op for `Class(args)` call
    /// sites where the class layout is statically known and `__new__`
    /// is the default.  Distinct from generic `Alloc` because the
    /// allocation size and finalizer are derived from the class layout
    /// rather than a fixed heap-block descriptor.
    ObjectNewBound,
    /// `ObjectNewBound` of a class whose plain layout the closed world
    /// proved (`OpIR::release_plan`): the `value` attr is the payload bytes,
    /// the allocation compiles its plan in, and it runs no Python. Its only
    /// exception is MemoryError from its own allocation.
    ObjectAllocPlanned,
    Free,
    LoadAttr,
    /// CPython's `LOAD_ATTR` in method form.
    ///
    /// Operands: `[receiver]`. The typed name identifies the attribute.
    /// Results: `[callable, self_or_null]`. When the attribute is a plain
    /// function on the receiver's type, `callable` is that function and
    /// `self_or_null` a new reference to the receiver; otherwise `callable`
    /// is the attribute and `self_or_null` the null sentinel
    /// (`molt_codegen_abi::loaded_method_null_bits`). Only operand 1 of one
    /// [`OpCode::CallLoadedMethod`] or [`OpCode::CallargsPushMethodReceiver`] may consume
    /// `self_or_null` (verified).
    LoadMethod,
    /// CPython's `LOAD_SPECIAL`: a special method (`__enter__`, `__exit__`)
    /// found by type-only lookup; an instance attribute never intercepts it.
    ///
    /// Operands: `[receiver]`. The typed name identifies the special method. Results as
    /// [`OpCode::LoadMethod`]; a missing method raises `TypeError`.
    LoadSpecialMethod,
    /// CPython's `LOAD_DEREF __class__` and `LOAD_SUPER_ATTR` in method form
    /// for zero-argument `super()`.
    ///
    /// Operands: `[class_cell, first_arg]`: the `__class__` cell and the
    /// method's first argument. The load reads the cell; an empty cell raises
    /// LOAD_DEREF's `NameError`. The typed name identifies the method. Results as
    /// [`OpCode::LoadMethod`], and no super object is created when the
    /// attribute is a plain function.
    LoadSuperMethod,
    StoreAttr,
    DelAttr,
    Index,
    /// Byte start, byte end and code-point length of one immutable split field.
    StringSplitFieldSpan,
    StringSplitFieldOrdAtBounds,
    StringSplitFieldEqAtBounds,
    StoreIndex,
    DelIndex,
    /// Delete a Python local slot: store the missing sentinel into the named
    /// local and release the previous slot occupant at this exact boundary.
    ///
    /// Operands: `[missing_sentinel, old_slot_value]`. Both operands are borrowed
    /// by the op; DropInsertion releases `old_slot_value` immediately after this
    /// op so finalizers observe the already-missing local.
    /// Result: the new local value in SSA form (`missing_sentinel`).
    /// Metadata: `_var` carries the Python local name through round-trips.
    DeleteVar,
    // Call
    Call,
    /// Ordinary class call carrying a candidate for the initializer selected after allocation.
    CallClassCandidate,
    CallMethod,
    /// CPython's `CALL` after a method load.
    ///
    /// Operands: `[callable, self_or_null, args...]`, the results of one
    /// [`OpCode::LoadMethod`] or [`OpCode::LoadSuperMethod`] and the positional
    /// arguments. With a receiver it calls `callable(self, *args)`; with the
    /// null sentinel it calls `callable(*args)`. A source call: it adopts every
    /// operand (`argument_custody`).
    CallLoadedMethod,
    /// Prefix an existing Stack CallArgs builder with a loaded receiver.
    /// Operands: `[builder, self_or_null]`; no results. The builder is borrowed,
    /// the nullable word is adopted on both continuations. Null is skipped;
    /// a real receiver is retained by the builder before its loaded owner drops.
    /// This runs before argument evaluation, so only Python objects (callable
    /// and builder) ever need frame storage across suspension.
    CallargsPushMethodReceiver,
    /// Named lookup carries arguments only; metadata-free lookup carries
    /// [name, arguments...]. Use builtin_call() for the executable contract.
    CallBuiltin,
    /// Fused `ord(container[index])`.
    ///
    /// Operands: `[container, index]`.
    /// Result: I64 code point on the successful path. This operation may
    /// raise for invalid indexing or invalid `ord()` inputs and therefore is
    /// not a transparent copy even though the legacy SimpleIR spelling is a
    /// compact helper op.
    OrdAt,
    // Box/unbox
    BoxVal,
    UnboxVal,
    // Late-TIR representation primitives and the cold runtime edge (HF-821)
    IsInlineInt,
    UnboxInlineInt,
    IsBoolWord,
    IsFloatWord,
    UnboxFloatWord,
    IntToFloat,
    /// Strict IEEE raw-f64 square root; domain policy belongs to late TIR.
    FloatSqrt,
    UnboxBoolWord,
    BoxInlineInt,
    CodeIs,
    DirectCall,
    /// The closure slot of a function object: the lexical environment a
    /// direct call of a closure target passes (final TIR, design 78 5.10).
    /// Operand: the function. Result: a borrowed view of its closure tuple.
    FunctionClosure,
    RecursionAdmits,
    RecursionCount,
    RecursionRelease,
    CallRuntime,
    // A source extension's native callable (late TIR)
    NativeSymbolAddr,
    CallNative,
    // Refcount
    IncRef,
    DecRef,
    /// A function-scope `del` of a local binding. Operand zero is the bound
    /// value. The effect survives DCE until terminal drop insertion releases
    /// the owned root at this statement or removes the boundary when the
    /// binding carries no ownership obligation.
    CustodyEnd,
    // Build containers
    BuildList,
    BuildDict,
    BuildTuple,
    BuildSet,
    BuildSlice,
    // Iteration
    GetIter,
    IterNext,
    /// Fused iter_next that produces (value, done_flag) directly,
    /// bypassing the tuple allocation + index ops.  Two results:
    /// results[0] = value, results[1] = done_flag.
    IterNextUnboxed,
    /// One iterator step and its item's two-target unpack, fused where the item
    /// is unobservable (pass `pair_unpack`). Operands: `[iterator]`. Results:
    /// `[first, second, done]`; `first` and `second` are owned and initialized
    /// only on the not-done edge.
    IterNextUnpack2,
    /// Exact Python sequence unpacking with a variable number of independently
    /// owned results.
    ///
    /// Operands: `[iterable]`. Results: one `DynBox` value per assignment
    /// target, including zero results for Python's empty unpack targets. The
    /// result count is the arity; no attribute restates it. The runtime ABI
    /// initializes every output slot to `None`, then transactionally
    /// publishes one owned `+1` value per slot only after exact-arity
    /// success.
    UnpackSequence,
    /// CPython `UNPACK_EX`, the starred-target unpack (`a, *b, c = it`).
    ///
    /// Operands: `[iterable]`. Payload: [`OpPayload::Star`] with the count of
    /// targets before the star. Results: those items, a new list holding the
    /// middle, then the remaining items. Same transaction as
    /// `UnpackSequence`: every result is owned on success, none on failure.
    UnpackStar,
    ForIter,
    // Generator
    AllocTask,
    StateSwitch,
    StateTransition,
    StateYield,
    /// Store the next activation state; does not suspend.
    StateSet,
    /// Test the scheduler sentinel without Python truthiness or callbacks.
    IsPending,
    /// Register this activation on a future; does not return or transfer it.
    TaskWait,
    ClosureLoad,
    ClosureStore,
    /// Publish Python argument-zero/class-cell custody to the active frame.
    /// Three borrowed boxed operands, no result. Replacing owners can finalize
    /// and raise; this internal service is not a Python call-return poll point.
    FrameContextSet,
    Yield,
    YieldFrom,
    // Exception
    Raise,
    CheckException,
    /// Read the runtime "exception pending" flag as a boolean value
    /// (`molt_exception_pending() != 0`).  Side-effecting / non-foldable:
    /// it observes mutable runtime state that no SSA/SCCP/GVN pass may prove
    /// constant, so the value (and any branch derived from it) is preserved.
    /// Used as the condition of the `loop_break_if_exception` CondBranch that
    /// exits an iterator-consumer loop on a mid-iteration raise.
    ExceptionPending,
    /// Read the thread's pending-work word as a boolean: true when a signal
    /// handler, a pending call or a scheduler request waits for the next
    /// async-work poll. It runs no work and cannot raise. The word is set
    /// from other threads and from signal context, so the read is pinned at
    /// its program point. A promoted module-level loop branches on it to the
    /// unpromoted loop, whose poll services the work.
    AsyncWorkPending,
    /// Read a function object's `__defaults__`/`__kwdefaults__` mutation version
    /// stamp (`molt_function_defaults_version_slot`).  Takes one arg (the
    /// function object) and yields the version as an inline int.  Side-effecting
    /// / non-foldable for the same reason as `ExceptionPending`: the slot is
    /// mutable runtime state (any `func.__defaults__ = ...` reassignment bumps
    /// it), so no SSA/SCCP/GVN/LICM pass may hoist or fold the read across a
    /// potential mutation.  The compile-time defaults-devirt deopt guard reads
    /// it once per call and branches `version == 0` (baked literal, fast) vs
    /// `!= 0` (live `__defaults__`/`__kwdefaults__` read).
    FunctionDefaultsVersion,
    TryStart,
    TryEnd,
    StateBlockStart,
    StateBlockEnd,
    // Constants
    /// Final-application ModuleRegistry row for canonical name in `s_value`.
    /// The result is a bounded u32 integer; reusable code never embeds its ID.
    ModuleSlot,
    ConstInt,
    /// Arbitrary-precision integer constant whose value does not fit the
    /// raw i64 fast-path window. The minimal signed big-endian bytes live in the `bytes`
    /// attr; lowering materializes it via `molt_bigint_from_bytes(ptr, len)`
    /// and the result is ALWAYS a boxed heap int (`DynBox` carrier — never
    /// `I64`, never RawI64Safe). First-class (not a `Copy` fallback) so the
    /// TIR-consuming LLVM backend defines the result value: as a fallback
    /// `Copy` with zero operands the result was silently left undefined and
    /// resolved to the `None` sentinel — a miscompile, not an error.
    ConstBigInt,
    ConstFloat,
    ConstStr,
    ConstBool,
    ConstNone,
    ConstBytes,
    // SSA
    Copy,
    // Import
    /// A literal import of a registry row with no writer (bedrock §13 D2):
    /// operand 0 is the row's boxed `ModuleId` (`ModuleSlot`, then `Box`).
    /// Result: an owned reference to the row's module. The warm path reads
    /// the row's ready word with an acquire load and retains it; a zero word
    /// takes the cold `molt_module_ensure(id)`, which owns recursion,
    /// threads, failure and retirement. The meaning lives once in
    /// `molt_codegen_abi::module_ready`; backends select instructions only.
    /// Impure: it may run the module body (bedrock §13 M2).
    ModuleImportClosed,
    ImportFrom,
    /// Read a module object from the runtime module cache by name.
    ///
    /// Operands: `[module_name_value]`.
    /// Result: dynamic Molt value (`module` object on hit, `None` on miss).
    /// This validates that the name is a string and increments the returned
    /// module handle on cache hits, so optimization passes must not treat it
    /// as a pure value copy.
    ModuleCacheGet,
    /// Write a module object into the runtime module cache by name.
    ///
    /// Operands: `[module_name_value, module_value]`.
    /// Result: none. This mutates the runtime module cache, refcounts the
    /// cached module entry, synchronizes `sys.modules`, and may run special
    /// bootstrap side effects for `sys`.
    ModuleCacheSet,
    /// Remove a module object from the runtime module cache by name.
    ///
    /// Operands: `[module_name_value]`.
    /// Result: none. This mutates the runtime module cache and `sys.modules`
    /// and may raise when the name is not a string.
    ModuleCacheDel,
    /// Read an attribute from a runtime module object.
    ///
    /// Operands: `[module_value, attr_name_value]`.
    /// Result: dynamic Molt value. This may raise when the module does
    /// not define the requested attribute, so optimization passes must
    /// not treat it as a pure value copy.
    ModuleGetAttr,
    /// Bind an attribute for a `from MODULE import name` statement.
    ///
    /// Operands: `[module_value, attr_name_value]`.
    /// Result: dynamic Molt value (the imported binding).
    ///
    /// Distinct from [`OpCode::ModuleGetAttr`] because CPython's `IMPORT_FROM`
    /// has import-specific failure semantics: a missing attribute is first
    /// retried as a `sys.modules["{module}.{name}"]` submodule lookup
    /// (circular-import recovery) and, on miss, raises
    /// `ImportError("cannot import name ...")` rather than `AttributeError`.
    /// For every optimization pass it behaves identically to `ModuleGetAttr`
    /// (effectful, may raise, DCE-preserved, DynBox result); only the runtime
    /// entrypoint and failure mode differ.
    ModuleImportFrom,
    /// Resolve a module global using CPython LOAD_GLOBAL semantics.
    ///
    /// Operands: `[module_value, global_name_value]`.
    /// Result: dynamic Molt value. This may fall back through builtins or
    /// raise `NameError`, so it is observable even when the result is dead.
    ModuleGetGlobal,
    /// The slot words compiled reads of one module's globals use in this
    /// activation (call_anatomy.md 4.5). Operand: the module's `ModuleSlot`
    /// id. Result: an inline int of the words' address shifted right by
    /// `GLOBAL_SLOT_BASE_SHIFT`. Pure within an activation, so GVN merges
    /// and LICM hoists it; it never raises.
    GlobalSlotBase,
    /// A read of a module global through its slot (call_anatomy.md 4.5).
    /// Operands: `[base, module_value, global_name_value]`; the op carries
    /// its `global_slot`. A bound slot is the value; an unbound one takes
    /// `ModuleGetGlobal`'s by-name path on the last two operands, with the
    /// same results, exceptions and effects.
    GlobalSlotGet,
    /// The cell block of one cell-eligible module (call_anatomy.md 4.5a): a
    /// fixed-address array in program data, one word per layout name. Attr
    /// `s_value` names the module. Result: an inline int of the block's
    /// address shifted right by `GLOBAL_SLOT_BASE_SHIFT`, the base a
    /// `GlobalSlotGet` reads. A link-time constant: pure, never raises.
    StaticCellBase,
    /// A store into a static cell (call_anatomy.md 4.5a). Operands:
    /// `[base, value]`; the op carries its `global_slot` (cell k of the
    /// block). Retains `value`, swaps it into the cell and releases the old
    /// word (`molt_codegen_abi::static_cell`). No runtime call, no result.
    StaticCellSet,
    /// A read of a static cell whose InitOnce store dominates it (HF-846,
    /// call_anatomy.md 4.5a). No operands; the op carries its `global_slot`
    /// (cell k of module M's block). The cell is bound and is never written
    /// again before module retirement, so the read is one load: no unbound
    /// test, no retain. The result holds no reference of its own; the cell
    /// owns it, and an escape retains it (`OwnershipRootFacts`). Pure.
    StaticCellLoad,
    /// Read a named module attribute through the `module_get_name` runtime
    /// entrypoint used by the current native/WASM import surface.
    ///
    /// Operands: `[module_value, attr_name_value]`.
    /// Result: dynamic Molt value. This delegates to module attribute lookup
    /// and therefore may raise.
    ModuleGetName,
    /// Set a module attribute through the runtime module dictionary path.
    ///
    /// Operands: `[module_value, attr_name_value, value]`.
    /// Result: none. This is not equivalent to generic StoreAttr: module
    /// assignment has module-dict and annotation-specific runtime semantics.
    ModuleSetAttr,
    /// Delete a module global through CPython module dictionary semantics.
    ///
    /// Operands: `[module_value, global_name_value]`.
    /// Result: none. This mutates the module dictionary and raises `NameError`
    /// when the binding is absent.
    ModuleDelGlobal,
    /// Delete a module global when present, suppressing absent-name errors.
    ///
    /// Operands: `[module_value, global_name_value]`.
    /// Result: none. This mutates the module dictionary and is used for
    /// compiler-generated cleanup where CPython requires missing cleanup names
    /// to be ignored. Invalid module operands remain observable errors.
    ModuleDelGlobalIfPresent,
    // IO / diagnostics
    WarnStderr,
    // Structured control flow (scf dialect)
    ScfIf,
    ScfFor,
    ScfWhile,
    ScfYield,
    /// A checked packed load. The raw i64 is meaningful only on success.
    TryBuffer2dLoadI64,
    /// Check the packed layout and integer operands, then commit one store.
    /// False means no memory was changed. True leaves only post-call work.
    TryBuffer2dStoreI64,
    /// Borrow packed backing on the success edge of a bounded region guard.
    TryAcquirePackedBuffer2d,
    /// Load a raw word through an admitted packed view.
    LoadPackedBuffer2d,
    /// Store a raw word through an admitted packed view.
    StorePackedBuffer2d,
    /// An inline field borrowed from a held, layout-proven receiver.
    ProbeInlineField,
    /// The inline arm of an unproven sequence iterator's step. Operands:
    /// `[iterator]`. Results: `[item, hit]`; on hit the iterator advanced and
    /// `item` is owned, on a miss nothing changed. Late TIR only.
    SequenceIterStep,
    /// A captured function and synchronous frame shape can use the current arena.
    FrameEntryAdmits,
    /// The active thread admits a quiescent region's frame and exception requirements.
    FrameRegionAdmits,
    /// An owned literal's cell in this output object has already been filled.
    StringLiteralCellReady,
}

/// Stable source-site coordinates carried through TIR.
///
/// `source_span` remains the byte-range carrier. This fact is explicitly
/// line/column based because the current frontend authority is the SimpleIR
/// `line` marker plus expression-level column offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct SourceSite {
    pub line: u32,
    pub col: Option<u32>,
    pub end_col: Option<u32>,
}

impl SourceSite {
    pub fn from_line_col(line: i64, col: Option<i64>, end_col: Option<i64>) -> Option<Self> {
        if line <= 0 || line > u32::MAX as i64 {
            return None;
        }
        let col = col.and_then(|value| u32::try_from(value).ok());
        let end_col = end_col.and_then(|value| u32::try_from(value).ok());
        Some(Self {
            line: line as u32,
            col,
            end_col,
        })
    }
}

/// Facts about definitions, allocations and eligible runtime call targets.
/// The backing storage is allocated only for operations with one of these facts.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct OpDefinitionFacts<N = TirNameId, C = super::op_routing::ClassDefinition> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exact_method: Option<crate::class_identity::ExactMethod<N, C>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub super_owners: Option<crate::class_identity::SuperOwners<C>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exact_field_slots: Option<Vec<(N, i64)>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_plan: Option<u16>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stable_instance_class: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_candidate: Option<crate::runtime_fn_generated::RuntimeFn>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<(TirNameId, i64)>() == 16);

impl<N, C> Default for OpDefinitionFacts<N, C> {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl<N, C> OpDefinitionFacts<N, C> {
    const EMPTY: Self = Self {
        exact_method: None,
        super_owners: None,
        exact_field_slots: None,
        release_plan: None,
        stable_instance_class: false,
        runtime_candidate: None,
    };

    fn map_field_names<M>(&self, mut name: impl FnMut(&N) -> M) -> Option<Vec<(M, i64)>> {
        self.exact_field_slots.as_ref().map(|slots| {
            slots
                .iter()
                .map(|(id, offset)| (name(id), *offset))
                .collect()
        })
    }
}

impl OpDefinitionFacts<String, String> {
    pub(super) fn intern(&self, names: &mut TirNameInterner) -> OpDefinitionFacts {
        OpDefinitionFacts {
            exact_method: self
                .exact_method
                .as_ref()
                .map(|method| method.intern(names)),
            super_owners: self
                .super_owners
                .as_ref()
                .map(|owners| owners.intern(names)),
            exact_field_slots: self.map_field_names(|name| names.intern(name)),
            release_plan: self.release_plan,
            stable_instance_class: self.stable_instance_class,
            runtime_candidate: self.runtime_candidate,
        }
    }
}

impl OpDefinitionFacts {
    pub fn by_content<'a>(
        &self,
        names: &'a TirNameInterner,
    ) -> OpDefinitionFacts<&'a str, &'a str> {
        self.project_names(names, std::convert::identity)
    }

    pub fn project_names<'a, N>(
        &self,
        names: &'a TirNameInterner,
        mut project: impl FnMut(&'a str) -> N,
    ) -> OpDefinitionFacts<N, N> {
        OpDefinitionFacts {
            exact_method: self
                .exact_method
                .as_ref()
                .map(|method| method.project_names(names, &mut project)),
            super_owners: self
                .super_owners
                .as_ref()
                .map(|owners| owners.project_names(names, &mut project)),
            exact_field_slots: self.map_field_names(|&name| project(names.resolve(name))),
            release_plan: self.release_plan,
            stable_instance_class: self.stable_instance_class,
            runtime_candidate: self.runtime_candidate,
        }
    }

    fn remap_names(&mut self, remap: &TirNameRemap) {
        if let Some(method) = &mut self.exact_method {
            method.0.remap_name(remap);
            method.1 = remap.resolve(method.1);
            method.2 = method.2.map(|name| remap.resolve(name));
        }
        if let Some(owners) = &mut self.super_owners {
            owners.defining.remap_name(remap);
            for (receiver, owner) in &mut owners.owners {
                receiver.remap_name(remap);
                owner.remap_name(remap);
            }
        }
        if let Some(slots) = &mut self.exact_field_slots {
            for (field, _) in slots {
                *field = remap.resolve(*field);
            }
        }
    }
}

/// Handler, pending-work and frame-slot facts left by source lowering and
/// refined by exception and frame placement.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExceptionFrameMetadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<ExceptionEdgeKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edge: Option<ExceptionEdgeKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub await_slot: Option<u32>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub lazy_handler_level: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub async_work_poll: bool,
    #[serde(skip_serializing_if = "crate::frame_entry::FrameAdmission::is_empty")]
    pub admission: crate::frame_entry::FrameAdmission,
}

/// The late-TIR work on a taken exception edge. The normal continuation
/// executes none of this body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExceptionEdgeBody {
    Unwind,
    Origin {
        location: Option<i64>,
        capture: crate::runtime_fn_generated::RuntimeFn,
    },
}

impl ExceptionEdgeBody {
    pub fn may_write_heap(self) -> bool {
        use crate::runtime_fn_generated::RuntimeEffects;

        match self {
            Self::Unwind => false,
            Self::Origin { capture, .. } => match capture.effects() {
                RuntimeEffects::NothrowRead => false,
                RuntimeEffects::Impure
                | RuntimeEffects::MayRaise
                | RuntimeEffects::NothrowWrite => true,
            },
        }
    }
}

/// The SimpleIR `var` field and the operand it supplied during SSA lift.
/// The spelling is transported separately from SSA value identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct SimpleIrVar<N = TirNameId> {
    pub name: N,
    /// One-based so the absent operand has a niche.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    operand: Option<std::num::NonZeroU32>,
}

const _: () = assert!(std::mem::size_of::<Option<SimpleIrVar>>() == 8);

impl<N> SimpleIrVar<N> {
    pub fn new(name: N, operand: Option<usize>) -> Self {
        Self {
            name,
            operand: operand.map(|index| {
                let index = u32::try_from(index).expect("SimpleIR operand index exceeds u32");
                std::num::NonZeroU32::new(index.checked_add(1).expect("operand index exhausted"))
                    .expect("encoded operand index is one-based")
            }),
        }
    }

    pub fn operand_index(&self) -> Option<usize> {
        self.operand.map(|index| (index.get() - 1) as usize)
    }

    pub(crate) fn map_name<T>(self, map: impl FnOnce(N) -> T) -> SimpleIrVar<T> {
        SimpleIrVar {
            name: map(self.name),
            operand: self.operand,
        }
    }
}

/// Proof of one exact result type. Only a fixed-width integer can carry an
/// exact result interval. The cold box is absent on unproven operations.
/// A container variant proves the value's class is exactly that builtin,
/// never a subclass, and claims nothing about its contents or storage
/// (`TirType::exact_container_outer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) enum ExactResultProof {
    I64(Option<super::numeric_facts::IntRange>),
    BigInt,
    Bool,
    F64,
    Str,
    None,
    Class(crate::ClassId),
    List,
    Tuple,
    Dict,
    Set,
}

/// A single operation in the TIR.
#[derive(Debug, Clone, PartialEq)]
pub struct TirOp {
    /// Preserved wire identity, separate from untyped payload attributes.
    pub origin: Option<crate::OpKind>,
    /// The runtime entry a `CallRuntime` op calls. The verifier requires it on
    /// `CallRuntime` and forbids it on every other op.
    pub runtime: Option<crate::runtime_fn_generated::RuntimeFn>,
    /// The compiled function a function-reference op names (HF-847 slice
    /// 1): an id in its module's function table, copied from
    /// `OpIR::callee`. The verifier forbids it on every other opcode and
    /// forbids a callee `s_value` beside it.
    pub callee: Option<crate::FunctionId>,
    /// Kept separately while the opcode payload representation is migrated.
    pub(crate) definition_facts: Option<Box<OpDefinitionFacts>>,
    pub(crate) flags: TirOpFlags,
    pub(crate) exact_result: Option<Box<ExactResultProof>>,
    pub(crate) argument_custody: Box<[ParameterCustody]>,
    pub(crate) routing: Option<Box<OpRouting>>,
    pub(crate) exception_frame: Option<Box<ExceptionFrameMetadata>>,
    /// Interned Python spelling on a named operation.
    pub(crate) name: Option<TirNameId>,
    pub(crate) simple_ir_var: Option<SimpleIrVar>,
    pub(crate) simple_ir_out: Option<TirNameId>,
    pub(crate) simple_ir_results: Box<[Option<TirNameId>]>,
    /// Dialect this operation belongs to.
    pub dialect: Dialect,
    /// The operation code.
    pub opcode: OpCode,
    /// SSA value operands (inputs).
    pub operands: Vec<ValueId>,
    /// SSA value results (outputs).
    pub results: Vec<ValueId>,
    /// The typed payload the opcode needs, if any (HF-1068).
    pub payload: OpPayload,
    /// Source location for diagnostics (byte offset range).
    pub source_span: Option<(u32, u32)>,
    pub(crate) source_site: Option<SourceSite>,
    pub(crate) source_op_index: Option<usize>,
}

/// The typed payload of an op (HF-1068): one closed variant per opcode
/// family that needs data beyond its operands and results. The verifier
/// checks that each opcode carries exactly the variant it requires.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
pub enum OpPayload {
    #[default]
    None,
    /// `UnpackStar`: where the starred target sits.
    Star(StarShape),
    /// Exact IEEE representation, including the sign of zero and NaN payloads.
    FloatBits(u64),
    Int(i64),
    Bool(bool),
    ExceptionLabel(i64),
    FieldOffset(i64),
    OwnedLiteral(Box<OwnedLiteral>),
    FrameEntry(i64),
    FrameHome(i64),
    PublishLocation(i64),
    ActivationSlot(i64),
    ResumeState(i64),
    CallArgumentForm(crate::CallArgumentForm),
    ClassLayout(Box<ClassLayout>),
    FfiDispatch(FfiDispatch),
    CodeSlotCount(u64),
    AllocationSize(i64),
    CallableArity(i64),
    BuiltinExceptionTag(i64),
    ExceptionFieldIndex(i64),
    FrameLocalsShared(bool),
}

/// The operand partition and runtime layout stamp of a class definition.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
pub struct ClassLayout {
    pub bases: usize,
    pub attributes: usize,
    pub size: i64,
    pub version: i64,
    pub flags: i64,
}

impl ClassLayout {
    pub fn from_wire(value: &str) -> Option<Self> {
        let mut fields = value.split(',').map(str::parse::<i64>);
        Some(Self {
            bases: usize::try_from(fields.next()?.ok()?).ok()?,
            attributes: usize::try_from(fields.next()?.ok()?).ok()?,
            size: fields.next()?.ok()?,
            version: fields.next()?.ok()?,
            flags: fields.next()?.ok()?,
        })
    }

    pub fn operand_count(&self) -> Option<usize> {
        self.attributes
            .checked_mul(2)?
            .checked_add(self.bases)?
            .checked_add(1)
    }

    pub fn wire_value(&self) -> String {
        format!(
            "{},{},{},{},{}",
            self.bases, self.attributes, self.size, self.version, self.flags
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
pub enum FfiDispatch {
    Bridge,
    Deopt,
}

impl FfiDispatch {
    pub fn from_wire(value: &str) -> Self {
        if value == "bridge" {
            Self::Bridge
        } else {
            Self::Deopt
        }
    }

    pub const fn wire_token(self) -> &'static str {
        match self {
            Self::Bridge => "bridge",
            Self::Deopt => "deopt",
        }
    }
}

/// Owned literal transport keeps the wire text and byte representations
/// distinct. A string with surrogates uses the byte representation.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
pub enum OwnedLiteral {
    Text(Box<str>),
    Bytes(Box<[u8]>),
}

impl std::fmt::Display for OpPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => Ok(()),
            Self::Int(value)
            | Self::ExceptionLabel(value)
            | Self::FieldOffset(value)
            | Self::FrameEntry(value)
            | Self::FrameHome(value)
            | Self::PublishLocation(value)
            | Self::ActivationSlot(value)
            | Self::ResumeState(value) => write!(f, "value={value}"),
            Self::OwnedLiteral(value) => write!(f, "literal={value:?}"),
            Self::CallArgumentForm(form) => write!(f, "call_form={form:?}"),
            Self::ClassLayout(layout) => write!(f, "layout={layout:?}"),
            Self::FfiDispatch(mode) => write!(f, "ffi={mode:?}"),
            Self::CodeSlotCount(count) => write!(f, "code_slots={count}"),
            Self::AllocationSize(bytes) => write!(f, "allocation_bytes={bytes}"),
            Self::CallableArity(arity) => write!(f, "arity={arity}"),
            Self::BuiltinExceptionTag(tag) => write!(f, "exception_tag={tag}"),
            Self::ExceptionFieldIndex(field) => write!(f, "exception_field={field}"),
            Self::FrameLocalsShared(shared) => write!(f, "shared={shared}"),
            Self::Bool(value) => write!(f, "value={value}"),
            Self::Star(shape) => write!(f, "star={}", shape.before),
            Self::FloatBits(bits) => write!(f, "float={:?}", f64::from_bits(*bits)),
        }
    }
}

impl OpPayload {
    pub fn numeric_wire_payload(
        opcode: OpCode,
        origin: Option<crate::OpKind>,
        value: i64,
    ) -> Option<Self> {
        use super::op_kinds_generated::{
            kind_to_opcode_table, numeric_immediate_for_kind_table, opcode_canonical_kind_table,
        };
        if let Some(payload) = opcode_canonical_kind_table(opcode)
            .and_then(|kind| numeric_immediate_for_kind_table(kind, value))
        {
            return Some(payload);
        }
        let kind = origin?;
        let mapped = kind_to_opcode_table(kind);
        if mapped == Some(opcode) || (mapped.is_none() && opcode == OpCode::Copy) {
            return numeric_immediate_for_kind_table(kind, value);
        }
        None
    }

    pub fn numeric_wire_value(&self) -> Option<i64> {
        match self {
            Self::FrameEntry(value)
            | Self::FrameHome(value)
            | Self::PublishLocation(value)
            | Self::ActivationSlot(value)
            | Self::ResumeState(value)
            | Self::AllocationSize(value)
            | Self::CallableArity(value)
            | Self::BuiltinExceptionTag(value)
            | Self::ExceptionFieldIndex(value) => Some(*value),
            Self::FrameLocalsShared(shared) => Some(i64::from(*shared)),
            _ => None,
        }
    }

    pub fn allocation_size(&self) -> Option<i64> {
        if let Self::AllocationSize(bytes) = self {
            Some(*bytes)
        } else {
            None
        }
    }

    pub fn callable_arity(&self) -> Option<i64> {
        if let Self::CallableArity(arity) = self {
            Some(*arity)
        } else {
            None
        }
    }

    pub fn builtin_exception_tag(&self) -> Option<i64> {
        if let Self::BuiltinExceptionTag(tag) = self {
            Some(*tag)
        } else {
            None
        }
    }

    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    pub fn int_value(&self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(*value),
            Self::None
            | Self::Star(_)
            | Self::FloatBits(_)
            | Self::Bool(_)
            | Self::ExceptionLabel(_)
            | Self::FieldOffset(_)
            | Self::OwnedLiteral(_)
            | Self::FrameEntry(_)
            | Self::FrameHome(_)
            | Self::PublishLocation(_)
            | Self::ActivationSlot(_)
            | Self::ResumeState(_)
            | Self::CallArgumentForm(_)
            | Self::ClassLayout(_)
            | Self::FfiDispatch(_)
            | Self::CodeSlotCount(_)
            | Self::AllocationSize(_)
            | Self::CallableArity(_)
            | Self::BuiltinExceptionTag(_)
            | Self::ExceptionFieldIndex(_)
            | Self::FrameLocalsShared(_) => None,
        }
    }

    pub fn bool_value(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            Self::None
            | Self::Star(_)
            | Self::FloatBits(_)
            | Self::Int(_)
            | Self::ExceptionLabel(_)
            | Self::FieldOffset(_)
            | Self::OwnedLiteral(_)
            | Self::FrameEntry(_)
            | Self::FrameHome(_)
            | Self::PublishLocation(_)
            | Self::ActivationSlot(_)
            | Self::ResumeState(_)
            | Self::CallArgumentForm(_)
            | Self::ClassLayout(_)
            | Self::FfiDispatch(_)
            | Self::CodeSlotCount(_)
            | Self::AllocationSize(_)
            | Self::CallableArity(_)
            | Self::BuiltinExceptionTag(_)
            | Self::ExceptionFieldIndex(_)
            | Self::FrameLocalsShared(_) => None,
        }
    }

    pub fn float(value: f64) -> Self {
        Self::FloatBits(value.to_bits())
    }

    pub fn float_value(&self) -> Option<f64> {
        match self {
            Self::FloatBits(bits) => Some(f64::from_bits(*bits)),
            Self::None
            | Self::Star(_)
            | Self::Int(_)
            | Self::Bool(_)
            | Self::ExceptionLabel(_)
            | Self::FieldOffset(_)
            | Self::OwnedLiteral(_)
            | Self::FrameEntry(_)
            | Self::FrameHome(_)
            | Self::PublishLocation(_)
            | Self::ActivationSlot(_)
            | Self::ResumeState(_)
            | Self::CallArgumentForm(_)
            | Self::ClassLayout(_)
            | Self::FfiDispatch(_)
            | Self::CodeSlotCount(_)
            | Self::AllocationSize(_)
            | Self::CallableArity(_)
            | Self::BuiltinExceptionTag(_)
            | Self::ExceptionFieldIndex(_)
            | Self::FrameLocalsShared(_) => None,
        }
    }

    pub fn literal_text(text: impl Into<Box<str>>) -> Self {
        Self::OwnedLiteral(Box::new(OwnedLiteral::Text(text.into())))
    }

    pub fn literal_bytes(bytes: impl Into<Box<[u8]>>) -> Self {
        Self::OwnedLiteral(Box::new(OwnedLiteral::Bytes(bytes.into())))
    }

    pub fn literal_text_value(&self) -> Option<&str> {
        match self {
            Self::OwnedLiteral(literal) => match literal.as_ref() {
                OwnedLiteral::Text(text) => Some(text),
                OwnedLiteral::Bytes(_) => None,
            },
            _ => None,
        }
    }

    pub fn literal_bytes_value(&self) -> Option<&[u8]> {
        match self {
            Self::OwnedLiteral(literal) => match literal.as_ref() {
                OwnedLiteral::Bytes(bytes) => Some(bytes),
                OwnedLiteral::Text(_) => None,
            },
            _ => None,
        }
    }
}

/// The shape of a starred unpack (CPython `UNPACK_EX`): `before` targets
/// precede the starred list. The results are the `before` items, the list,
/// then the remaining items, so `after` derives from the result count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
pub struct StarShape {
    pub before: u32,
}

impl StarShape {
    /// The targets after the starred list for an op with `results` results,
    /// or `None` when the shape does not fit.
    pub fn after(self, results: usize) -> Option<usize> {
        results.checked_sub(self.before as usize + 1)
    }
}

/// Legacy identity metadata is rejected, never interpreted as a second kind channel.
/// Retired dictionary keys cannot be used to smuggle a second payload.
pub fn operation_carries_name(opcode: OpCode, origin: Option<crate::OpKind>) -> bool {
    super::op_kinds_generated::opcode_has_ssa_name_table(opcode)
        || (opcode == OpCode::Copy && origin.is_some_and(|kind| kind.program_slot_kind().is_some()))
}

/// Byte offsets used by field load, store and probe operations.
pub fn has_field_offset(opcode: OpCode, origin: Option<crate::OpKind>) -> bool {
    use crate::OpKind;
    opcode == OpCode::ProbeInlineField
        || origin.is_some_and(|kind| {
            matches!(
                kind,
                OpKind::Load
                    | OpKind::GuardedLoad
                    | OpKind::GuardedFieldGet
                    | OpKind::Store
                    | OpKind::GuardedFieldSet
            ) && super::op_kinds_generated::kind_to_opcode_table(kind) == Some(opcode)
        })
}

/// Executable builtin identity, separate from positional arguments. A name
/// selects runtime builtin lookup; it does not prove a fixed callable, purity,
/// argument admission, or the result type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinCallTarget<'a, T> {
    Named(&'a str),
    Dynamic(&'a T),
}

#[derive(Debug, Clone, Copy)]
pub struct BuiltinCallView<'a, T> {
    pub target: BuiltinCallTarget<'a, T>,
    pub arguments: &'a [T],
    /// Specialized source operations retain their backend-supported spelling.
    /// In particular, range_new is a primitive, unlike mutable builtin range.
    pub wire_kind: crate::OpKind,
}

impl<'a, T> BuiltinCallView<'a, T> {
    /// The frontend has already composed the displayed objects and
    /// delimiters. Each operand is a borrowed call to this entry.
    pub fn display_entry(&self) -> Option<crate::runtime_fn_generated::RuntimeFn> {
        matches!(
            self.wire_kind,
            crate::OpKind::Print | crate::OpKind::BuiltinPrint
        )
        .then_some(crate::runtime_fn_generated::RuntimeFn::PrintObj)
    }

    pub fn named_target(&self) -> Option<&'a str> {
        match &self.target {
            BuiltinCallTarget::Named(name) => Some(*name),
            BuiltinCallTarget::Dynamic(_) => None,
        }
    }
}

/// The sole CallBuiltin identity/operand convention. Named metadata carries
/// every positional argument in operands; a name is NEVER duplicated in slot
/// zero. Only metadata-free dynamic lookup takes its name from operand zero.
/// This generic projection also serves analyses over operand facts.
pub fn builtin_call_view<'a, T>(
    op: &TirOp,
    names: &'a TirNameInterner,
    operands: &'a [T],
) -> Option<BuiltinCallView<'a, T>> {
    if op.opcode != OpCode::CallBuiltin
        || op.callee.is_some()
        || op.routing().runtime_symbol.is_some()
        || op.routing().native_callable_symbol.is_some()
        || op.routing().native_callable_export.is_some()
    {
        return None;
    }
    let name = op.name_id();
    if name.is_some_and(|id| names.resolve(id).is_empty()) {
        return None;
    }
    let (target, arguments, wire_kind) = match op.origin {
        Some(crate::OpKind::RangeNew)
            if name.is_none_or(|id| Some(id) == names.find("range")) && operands.len() == 3 =>
        {
            (
                BuiltinCallTarget::Named("range"),
                operands,
                crate::OpKind::RangeNew,
            )
        }
        Some(kind @ (crate::OpKind::Print | crate::OpKind::BuiltinPrint))
            if name.is_none_or(|id| {
                Some(id) == names.find("print")
                    || (kind == crate::OpKind::BuiltinPrint
                        && Some(id) == names.find("builtin_print"))
            }) =>
        {
            (BuiltinCallTarget::Named("print"), operands, kind)
        }
        Some(_) => return None,
        None => match name {
            Some(name) => (
                BuiltinCallTarget::Named(names.resolve(name)),
                operands,
                crate::OpKind::CallBuiltin,
            ),
            None => {
                let (name, arguments) = operands.split_first()?;
                (
                    BuiltinCallTarget::Dynamic(name),
                    arguments,
                    crate::OpKind::CallBuiltin,
                )
            }
        },
    };
    Some(BuiltinCallView {
        target,
        arguments,
        wire_kind,
    })
}

/// An `alloc_task`'s operands: the function whose code the task runs (or None
/// for a runtime-native poll, which has no Python frame), then the words its
/// payload slots take, in order. The function is borrowed: its globals,
/// builtins and code become the task's frame context (`__name__`, tracebacks,
/// `gi_frame`); each payload word is retained into its slot.
/// Every producer and consumer reads the layout through this function.
pub fn alloc_task_operands<T>(operands: &[T]) -> (&T, &[T]) {
    operands
        .split_first()
        .expect("alloc_task names the function whose code the task runs")
}

/// Which unpack entry an unpack op calls.
#[derive(Clone, Copy)]
pub enum Unpack {
    /// `UnpackSequence`: exactly one target per result.
    Exact,
    /// `UnpackStar`: `before` targets, the starred list, then `after`.
    Star { before: usize, after: usize },
}

impl Unpack {
    /// The shape of `op`, or None for a malformed op. The verifier admits a
    /// star only on `UnpackStar`; an exact unpack is the opcode or, for an
    /// op the lift preserved, its origin kind.
    pub fn of(op: &TirOp) -> Option<Self> {
        if let OpPayload::Star(shape) = op.payload {
            return Some(Self::Star {
                before: shape.before as usize,
                after: shape.after(op.results.len())?,
            });
        }
        (matches!(op.payload, OpPayload::None)
            && (op.opcode == OpCode::UnpackSequence
                || op.origin == Some(crate::OpKind::UnpackSequence)))
        .then_some(Self::Exact)
    }
}

/// A bare SSA move has no heap effect. Preserved operations must carry
/// the registry's explicit move classification before they can forward.
pub fn copy_kind_is_explicit_no_heap_move(kind: Option<crate::OpKind>) -> bool {
    kind.is_none_or(super::op_kinds_generated::copy_kind_is_explicit_no_heap_move_table)
}

impl TirOp {
    pub fn flags(&self) -> TirOpFlags {
        self.flags
    }

    pub fn set_flags(&mut self, flags: TirOpFlags) {
        self.flags = flags;
    }

    pub fn has_flag(&self, flag: TirOpFlag) -> bool {
        self.flags.contains(flag)
    }

    pub fn set_flag(&mut self, flag: TirOpFlag, enabled: bool) {
        self.flags.set(flag, enabled);
    }

    pub fn with_flag(mut self, flag: TirOpFlag, enabled: bool) -> Self {
        self.set_flag(flag, enabled);
        self
    }

    pub fn set_runtime_requirements(
        &mut self,
        requirements: super::op_kinds_generated::SimpleIrRuntimeRequirements,
    ) {
        self.flags.set_requirements(requirements);
    }

    pub fn name_id(&self) -> Option<TirNameId> {
        self.name
    }

    pub fn name<'a>(&self, names: &'a TirNameInterner) -> Option<&'a str> {
        self.name.map(|id| names.resolve(id))
    }

    pub fn set_name(&mut self, name: Option<TirNameId>) {
        self.name = name;
    }

    #[must_use]
    pub fn with_name(mut self, name: TirNameId) -> Self {
        self.name = Some(name);
        self
    }

    pub fn simple_ir_var(&self) -> Option<SimpleIrVar> {
        self.simple_ir_var
    }

    pub fn set_simple_ir_var(&mut self, var: Option<SimpleIrVar>) {
        self.simple_ir_var = var;
    }

    pub fn with_simple_ir_var(mut self, var: SimpleIrVar) -> Self {
        self.simple_ir_var = Some(var);
        self
    }

    pub fn simple_ir_var_spelling<'a>(&self, names: &'a TirNameInterner) -> Option<&'a str> {
        self.simple_ir_var().map(|var| names.resolve(var.name))
    }

    pub fn simple_ir_out(&self) -> Option<TirNameId> {
        self.simple_ir_out
    }

    pub fn set_simple_ir_out(&mut self, out: Option<TirNameId>) {
        self.simple_ir_out = out;
    }

    pub fn with_simple_ir_out(mut self, out: TirNameId) -> Self {
        self.set_simple_ir_out(Some(out));
        self
    }

    pub fn simple_ir_out_spelling<'a>(&self, names: &'a TirNameInterner) -> Option<&'a str> {
        self.simple_ir_out().map(|out| names.resolve(out))
    }

    pub fn simple_ir_result_name(&self, index: usize) -> Option<TirNameId> {
        self.simple_ir_results.get(index).copied().flatten()
    }

    pub fn simple_ir_result_names(&self) -> &[Option<TirNameId>] {
        &self.simple_ir_results
    }

    pub fn set_simple_ir_result_names(&mut self, mut names: Vec<Option<TirNameId>>) {
        while names.last() == Some(&None) {
            names.pop();
        }
        self.simple_ir_results = names.into_boxed_slice();
    }

    pub fn without_simple_ir_result_names(mut self) -> Self {
        self.clear_simple_ir_result_names();
        self
    }

    pub fn clear_simple_ir_result_names(&mut self) {
        self.simple_ir_out = None;
        self.simple_ir_results = Box::default();
    }

    pub fn remap_names(&mut self, remap: &TirNameRemap) {
        self.simple_ir_out = self.simple_ir_out.map(|name| remap.resolve(name));
        for name in self.simple_ir_results.iter_mut().flatten() {
            *name = remap.resolve(*name);
        }
        self.name = self.name.map(|name| remap.resolve(name));
        self.simple_ir_var = self
            .simple_ir_var
            .map(|var| var.map_name(|name| remap.resolve(name)));
        if let Some(routing) = &mut self.routing {
            routing.remap_names(remap);
        }
        if let Some(facts) = &mut self.definition_facts {
            facts.remap_names(remap);
        }
    }

    pub fn has_definition_facts(&self) -> bool {
        self.definition_facts.is_some()
    }

    pub fn definition_facts(&self) -> &OpDefinitionFacts {
        const EMPTY: OpDefinitionFacts = OpDefinitionFacts::EMPTY;
        self.definition_facts.as_deref().unwrap_or(&EMPTY)
    }

    pub fn set_definition_facts(&mut self, facts: OpDefinitionFacts) {
        self.definition_facts = (facts != OpDefinitionFacts::default()).then(|| Box::new(facts));
    }

    pub fn set_runtime_candidate(
        &mut self,
        candidate: Option<crate::runtime_fn_generated::RuntimeFn>,
    ) {
        if let Some(candidate) = candidate {
            self.definition_facts
                .get_or_insert_with(Box::default)
                .runtime_candidate = Some(candidate);
        } else if let Some(facts) = &mut self.definition_facts {
            facts.runtime_candidate = None;
            if **facts == OpDefinitionFacts::default() {
                self.definition_facts = None;
            }
        }
    }

    pub fn has_routing(&self) -> bool {
        self.routing.is_some()
    }

    pub fn routing(&self) -> &OpRouting {
        self.routing.as_deref().unwrap_or(&OpRouting::EMPTY)
    }

    pub fn set_routing(&mut self, routing: OpRouting) {
        if routing == OpRouting::EMPTY {
            self.routing = None;
        } else {
            *self.routing.get_or_insert_with(Box::default).as_mut() = routing;
        }
    }

    pub(crate) fn update_routing(&mut self, update: impl FnOnce(&mut OpRouting)) {
        if let Some(routing) = &mut self.routing {
            update(routing);
            if **routing == OpRouting::EMPTY {
                self.routing = None;
            }
        } else {
            let mut routing = OpRouting::EMPTY;
            update(&mut routing);
            self.set_routing(routing);
        }
    }

    #[must_use]
    pub fn with_routing(mut self, routing: OpRouting) -> Self {
        self.set_routing(routing);
        self
    }

    pub fn task_kind(&self) -> Option<crate::task_kind::TaskKind> {
        self.routing().task_kind
    }

    /// The result denotes stack storage owned by the activation.
    pub fn reserves_activation_place(&self) -> bool {
        use super::op_kinds_generated::{ActivationSlot, activation_slot};
        activation_slot(self.opcode) == Some(ActivationSlot::Reserve)
    }

    /// Operand that borrows a spliced activation's identity slot.
    pub fn spliced_frame_identity_operand(&self) -> Option<usize> {
        use crate::runtime_fn_generated::RuntimeFn;

        use super::op_kinds_generated::{ActivationSlot, activation_slot};
        if activation_slot(self.opcode) == Some(ActivationSlot::Occupied) {
            return Some(0);
        }
        match self.runtime {
            Some(RuntimeFn::SplicedFrameLink) => Some(2),
            Some(RuntimeFn::SplicedFrameFinish) => Some(0),
            _ => None,
        }
    }

    /// A Molt-dialect op with no attributes, origin, runtime entry or span.
    pub fn new(opcode: OpCode, operands: Vec<ValueId>, results: Vec<ValueId>) -> Self {
        Self {
            origin: None,
            runtime: None,
            callee: None,
            definition_facts: None,
            flags: Default::default(),
            exact_result: None,
            argument_custody: Box::default(),
            routing: None,
            exception_frame: None,
            name: None,
            simple_ir_var: None,
            simple_ir_out: None,
            simple_ir_results: Box::default(),
            dialect: Dialect::Molt,
            opcode,
            operands,
            results,
            payload: OpPayload::None,
            source_span: None,
            source_site: None,
            source_op_index: None,
        }
    }

    /// The op in another dialect.
    #[must_use]
    pub fn with_dialect(mut self, dialect: Dialect) -> Self {
        self.dialect = dialect;
        self
    }

    /// The op with another opcode.
    #[must_use]
    pub fn with_opcode(mut self, opcode: OpCode) -> Self {
        self.opcode = opcode;
        self
    }

    /// The op with these operands.
    #[must_use]
    pub fn with_operands(mut self, operands: Vec<ValueId>) -> Self {
        self.operands = operands;
        self
    }

    /// The op with these results.
    #[must_use]
    pub fn with_results(mut self, results: Vec<ValueId>) -> Self {
        self.results = results;
        self
    }

    /// The op with this typed payload.
    #[must_use]
    pub fn with_payload(mut self, payload: OpPayload) -> Self {
        self.payload = payload;
        self
    }

    pub fn const_int(value: i64, result: ValueId) -> Self {
        Self::new(OpCode::ConstInt, vec![], vec![result]).with_payload(OpPayload::Int(value))
    }

    pub fn const_bool(value: bool, result: ValueId) -> Self {
        Self::new(OpCode::ConstBool, vec![], vec![result]).with_payload(OpPayload::Bool(value))
    }

    pub fn const_float(value: f64, result: ValueId) -> Self {
        Self::new(OpCode::ConstFloat, vec![], vec![result]).with_payload(OpPayload::float(value))
    }

    pub fn const_str(text: impl Into<Box<str>>, result: ValueId) -> Self {
        Self::new(OpCode::ConstStr, vec![], vec![result])
            .with_payload(OpPayload::literal_text(text))
    }

    pub fn string_literal_cell_ready(
        provider: crate::FunctionId,
        bytes: impl Into<Box<[u8]>>,
        result: ValueId,
    ) -> Self {
        let mut op = Self::new(OpCode::StringLiteralCellReady, vec![], vec![result])
            .with_payload(OpPayload::literal_bytes(bytes));
        op.callee = Some(provider);
        op
    }

    /// The function-local label named by an exception operation.
    pub fn exception_label(&self) -> Option<i64> {
        match self.payload {
            OpPayload::ExceptionLabel(label) => Some(label),
            OpPayload::None
            | OpPayload::Star(_)
            | OpPayload::FloatBits(_)
            | OpPayload::Int(_)
            | OpPayload::Bool(_)
            | OpPayload::FieldOffset(_)
            | OpPayload::OwnedLiteral(_)
            | OpPayload::FrameEntry(_)
            | OpPayload::FrameHome(_)
            | OpPayload::PublishLocation(_)
            | OpPayload::ActivationSlot(_)
            | OpPayload::ResumeState(_)
            | OpPayload::CallArgumentForm(_)
            | OpPayload::ClassLayout(_)
            | OpPayload::FfiDispatch(_)
            | OpPayload::CodeSlotCount(_)
            | OpPayload::AllocationSize(_)
            | OpPayload::CallableArity(_)
            | OpPayload::BuiltinExceptionTag(_)
            | OpPayload::ExceptionFieldIndex(_)
            | OpPayload::FrameLocalsShared(_) => None,
        }
    }

    pub fn set_exception_label(&mut self, label: Option<i64>) {
        self.payload = label.map_or(OpPayload::None, OpPayload::ExceptionLabel);
    }

    pub fn with_exception_label(mut self, label: i64) -> Self {
        self.set_exception_label(Some(label));
        self
    }

    pub fn field_offset(&self) -> Option<i64> {
        match self.payload {
            OpPayload::FieldOffset(offset) => Some(offset),
            _ => None,
        }
    }

    /// Explicit object credit, including source lifetime boundaries and
    /// preserved aliases. The balance table alone describes optimizer pairs.
    pub fn reference_effect(&self) -> super::op_kinds_generated::RefcountBalanceRole {
        use super::op_kinds_generated::{
            RefcountBalanceRole, copy_kind_mints_owned_alias_ref_table,
            opcode_refcount_balance_role_table,
        };
        use crate::OpKind;
        match (self.opcode, self.origin) {
            (OpCode::CustodyEnd, _) | (OpCode::Copy, Some(OpKind::Release)) => {
                RefcountBalanceRole::Decrement
            }
            (OpCode::Copy, Some(kind))
                if kind == OpKind::Borrow || copy_kind_mints_owned_alias_ref_table(kind) =>
            {
                RefcountBalanceRole::Increment
            }
            _ => opcode_refcount_balance_role_table(self.opcode),
        }
    }

    /// Frame operations can retain their source identity on a Copy.
    pub fn frame_dispatch_kind(&self) -> Option<crate::OpKind> {
        if self.opcode == OpCode::FrameSetLocation {
            Some(crate::OpKind::FrameSetLocation)
        } else if self.opcode == OpCode::Copy {
            self.origin
        } else {
            None
        }
    }

    pub fn frame_entry_value(&self) -> Option<i64> {
        match self.payload {
            OpPayload::FrameEntry(value) => Some(value),
            _ => None,
        }
    }

    pub fn frame_home_index(&self) -> Option<i64> {
        match self.payload {
            OpPayload::FrameHome(index) => Some(index),
            _ => None,
        }
    }

    pub fn published_location(&self) -> Option<i64> {
        match self.payload {
            OpPayload::PublishLocation(location) => Some(location),
            _ => None,
        }
    }

    pub fn publish_location(location: i64) -> Self {
        Self::new(OpCode::FrameSetLocation, vec![], vec![])
            .with_payload(OpPayload::PublishLocation(location))
    }

    pub fn activation_slot_offset(&self) -> Option<i64> {
        match self.payload {
            OpPayload::ActivationSlot(offset) => Some(offset),
            _ => None,
        }
    }

    pub fn resume_state(&self) -> Option<i64> {
        match self.payload {
            OpPayload::ResumeState(state) => Some(state),
            _ => None,
        }
    }

    pub fn set_field_offset(&mut self, offset: i64) {
        self.payload = OpPayload::FieldOffset(offset);
    }

    pub fn with_field_offset(mut self, offset: i64) -> Self {
        self.set_field_offset(offset);
        self
    }

    /// The op with this wire identity, or none.
    #[must_use]
    pub fn with_origin(mut self, origin: impl Into<Option<crate::OpKind>>) -> Self {
        self.origin = origin.into();
        self
    }

    /// The op with this runtime entry, or none.
    #[must_use]
    pub fn with_runtime(
        mut self,
        runtime: impl Into<Option<crate::runtime_fn_generated::RuntimeFn>>,
    ) -> Self {
        self.runtime = runtime.into();
        self
    }

    /// The op with this compiled callee, or none.
    #[must_use]
    pub fn with_callee(mut self, callee: impl Into<Option<crate::FunctionId>>) -> Self {
        self.callee = callee.into();
        self
    }

    /// The op with this source byte range, or none.
    #[must_use]
    pub fn with_span(mut self, span: impl Into<Option<(u32, u32)>>) -> Self {
        self.source_span = span.into();
        self
    }

    pub fn exception_frame_metadata(&self) -> ExceptionFrameMetadata {
        self.exception_frame.as_deref().copied().unwrap_or_default()
    }

    pub fn set_exception_frame_metadata(&mut self, metadata: ExceptionFrameMetadata) {
        if metadata == ExceptionFrameMetadata::default() {
            self.exception_frame = None;
        } else {
            *self
                .exception_frame
                .get_or_insert_with(Box::default)
                .as_mut() = metadata;
        }
    }

    #[must_use]
    pub fn with_exception_frame_metadata(mut self, metadata: ExceptionFrameMetadata) -> Self {
        self.set_exception_frame_metadata(metadata);
        self
    }

    pub fn frame_admission(&self) -> crate::frame_entry::FrameAdmission {
        self.exception_frame
            .as_ref()
            .map_or_else(Default::default, |metadata| metadata.admission)
    }

    pub fn set_frame_admission(&mut self, admission: crate::frame_entry::FrameAdmission) {
        self.set_exception_frame_metadata(ExceptionFrameMetadata {
            admission,
            ..self.exception_frame_metadata()
        });
    }

    pub fn exception_source_kind(&self) -> Option<ExceptionEdgeKind> {
        self.exception_frame.as_ref()?.source
    }

    pub fn set_exception_source_kind(&mut self, kind: Option<ExceptionEdgeKind>) {
        self.set_exception_frame_metadata(ExceptionFrameMetadata {
            source: kind,
            ..self.exception_frame_metadata()
        });
    }

    pub fn exception_edge_kind(&self) -> Option<ExceptionEdgeKind> {
        self.exception_frame.as_ref()?.edge
    }

    pub fn exception_edge_body(&self) -> Option<ExceptionEdgeBody> {
        if self.opcode != OpCode::CheckException {
            return None;
        }
        match self.exception_edge_kind()? {
            ExceptionEdgeKind::Unwind => Some(ExceptionEdgeBody::Unwind),
            ExceptionEdgeKind::Origin => Some(ExceptionEdgeBody::Origin {
                location: self.frame_location(),
                capture: crate::runtime_fn_generated::RuntimeFn::ExceptionFrameOrigin,
            }),
        }
    }

    /// An unverified check cannot establish that its taken path is empty.
    pub fn exception_edge_may_write_heap(&self) -> bool {
        self.opcode == OpCode::CheckException
            && self
                .exception_edge_body()
                .is_none_or(ExceptionEdgeBody::may_write_heap)
    }

    pub(crate) fn exception_edge_diagnostics(&self) -> [Option<&'static str>; 2] {
        if self.opcode != OpCode::CheckException {
            return [None, None];
        }
        [
            self.exception_edge_body()
                .is_none()
                .then_some("exceptional check requires a typed Origin or Unwind source"),
            self.exception_source_kind().is_some().then_some(
                "exception producer requires a typed source kind separate from check edge kind",
            ),
        ]
    }

    pub fn set_exception_edge_kind(&mut self, kind: ExceptionEdgeKind) {
        self.exception_frame.get_or_insert_with(Box::default).edge = Some(kind);
    }

    #[must_use]
    pub fn with_exception_edge_kind(mut self, kind: ExceptionEdgeKind) -> Self {
        self.set_exception_edge_kind(kind);
        self
    }

    /// Bind the physical result after the handler arguments. As an SSA operand
    /// it follows ordinary value substitution, cloning and serialization.
    pub fn bind_checked_invocation(&mut self, physical: ValueId) {
        assert_eq!(self.opcode, OpCode::CheckException);
        assert!(!self.has_checked_invocation_binding());
        self.set_flag(TirOpFlag::CheckedInvocation, true);
        self.operands.push(physical);
    }

    pub fn checked_invocation_source(&self) -> Option<ValueId> {
        if self.opcode == OpCode::CheckException
            && matches!(self.origin, None | Some(crate::OpKind::CheckException))
            && self.results.is_empty()
            && self.has_checked_invocation_binding()
            && self.exception_edge_kind().is_some()
        {
            self.operands.last().copied()
        } else {
            None
        }
    }

    pub fn has_checked_invocation_binding(&self) -> bool {
        self.has_flag(TirOpFlag::CheckedInvocation)
    }

    /// Only these values bind the handler's block arguments. The checked
    /// invocation source identifies the pending-state observation on both paths.
    pub fn exception_payload(&self) -> &[ValueId] {
        if self.checked_invocation_source().is_some() {
            &self.operands[..self.operands.len() - 1]
        } else {
            &self.operands
        }
    }

    /// The site LocationId an Origin check materializes on its cold edges.
    pub fn frame_location(&self) -> Option<i64> {
        self.exception_frame.as_ref()?.location
    }

    pub fn set_frame_location(&mut self, location: i64) {
        self.exception_frame
            .get_or_insert_with(Box::default)
            .location = Some(location);
    }

    pub fn function_reference_role(&self) -> crate::FunctionReferenceRole {
        self.origin
            .or_else(|| super::op_kinds_generated::opcode_canonical_kind_table(self.opcode))
            .map_or(crate::FunctionReferenceRole::None, |kind| {
                kind.function_reference_role()
                    .with_python_signature(|| self.python_signature().is_some())
            })
    }

    /// The runtime entry that implements this numeric op on boxed operands:
    /// the entry of its wire identity (its origin, else its opcode's canonical
    /// kind). An in-place opcode or origin thus selects `molt_inplace_*`, which
    /// tries `__i<op>__` before the binary chain, as CPython requires; alias
    /// spellings (`shl`, `unary_neg`) share their entry. One rule for every
    /// backend and the late lowering stage.
    pub fn numeric_runtime(&self) -> Option<crate::runtime_fn_generated::RuntimeFn> {
        use crate::runtime_fn_generated::numeric_runtime_fn;
        self.origin.and_then(numeric_runtime_fn).or_else(|| {
            super::op_kinds_generated::opcode_canonical_kind_table(self.opcode)
                .and_then(numeric_runtime_fn)
        })
    }

    pub fn builtin_call<'a>(
        &'a self,
        names: &'a TirNameInterner,
    ) -> Option<BuiltinCallView<'a, ValueId>> {
        (self.has_valid_shape() && self.results.len() <= 1)
            .then(|| builtin_call_view(self, names, &self.operands))
            .flatten()
    }

    /// The operand observed by the explicit length primitive. A mutable
    /// public call named len does not establish a length observation.
    pub fn length_argument(&self) -> Option<ValueId> {
        if !self.has_valid_shape() || self.results.len() != 1 {
            return None;
        }
        if self.opcode == OpCode::Copy
            && self.origin == Some(crate::OpKind::Len)
            && let [argument] = self.operands.as_slice()
        {
            return Some(*argument);
        }
        None
    }

    /// A direct fixed-offset field load: one object operand, one result,
    /// nonnegative byte offset, and no Python attribute dispatch. Guarded and
    /// generic forms may fall back to the full attribute protocol and are not
    /// admitted by this projection. A fused async-work poll is also excluded.
    pub fn plain_typed_slot_load(&self) -> Option<(ValueId, i64)> {
        if self.opcode != OpCode::LoadAttr
            || self.operands.len() != 1
            || self.results.len() != 1
            || self.is_async_work_poll()
        {
            return None;
        }
        if self.origin != Some(crate::OpKind::Load) {
            return None;
        }
        self.field_offset()
            .filter(|offset| *offset >= 0)
            .map(|offset| (self.operands[0], offset))
    }

    /// A direct fixed-offset field store: `[object, value]`, nonnegative byte
    /// offset, and no Python attribute dispatch. Guarded/generic stores have
    /// different operand contracts and are not admitted by this projection.
    /// Fused async-work polls are not plain stores: eliminating or forwarding
    /// through them would discard an operand-independent callback boundary.
    pub fn plain_typed_slot_store(&self) -> Option<(ValueId, i64)> {
        if self.opcode != OpCode::StoreAttr
            || self.operands.len() != 2
            || !self.results.is_empty()
            || self.is_async_work_poll()
        {
            return None;
        }
        if self.origin != Some(crate::OpKind::Store) {
            return None;
        }
        self.field_offset()
            .filter(|offset| *offset >= 0)
            .map(|offset| (self.operands[0], offset))
    }

    pub fn source_site(&self) -> Option<SourceSite> {
        self.source_site
    }

    pub fn set_source_site(&mut self, site: SourceSite) {
        self.source_site = Some(site);
    }

    pub fn source_op_index(&self) -> Option<usize> {
        self.source_op_index
    }

    pub fn set_source_op_index(&mut self, op_idx: usize) {
        self.source_op_index = Some(op_idx);
    }

    pub fn inherit_source_from(&mut self, other: &TirOp) {
        self.source_span = other.source_span;
        if let Some(site) = other.source_site() {
            self.set_source_site(site);
        }
        if let Some(op_idx) = other.source_op_index() {
            self.set_source_op_index(op_idx);
        }
    }

    /// Custody of the operand at `index`. This op adopts a `Transferred`
    /// operand's reference on its normal and its exceptional continuation,
    /// whether or not a callee runs. A projection that does not name every
    /// operand is malformed and is never guessed.
    pub fn operand_custody(&self, index: usize) -> ParameterCustody {
        self.argument_custody()
            .map_or(ParameterCustody::Borrowed, |custody| custody[index])
    }

    /// The module global slot this op reads or stores (call_anatomy.md 4.5).
    pub fn global_slot(&self) -> Option<crate::ir::GlobalSlotRef<TirNameId>> {
        self.routing().global_slot
    }

    /// The compiled method site this op belongs to (call_anatomy.md 4.5).
    pub fn method_site(&self) -> Option<MethodSiteId> {
        self.routing().method_site
    }

    /// Whether the program proved this guarded call's callee is its target's
    /// function object (HF-846 slice 2, `OpIR::proven_target`), or that this
    /// method load selects a proven member and runs no code.
    pub fn proven_target(&self) -> bool {
        self.has_flag(TirOpFlag::ProvenTarget)
    }

    pub fn set_proven_target(&mut self, proven: bool) {
        self.set_flag(TirOpFlag::ProvenTarget, proven);
    }

    pub fn set_method_site(&mut self, site: Option<MethodSiteId>) {
        self.update_routing(|routing| routing.method_site = site);
    }

    pub fn set_global_slot(&mut self, slot: Option<crate::ir::GlobalSlotRef<TirNameId>>) {
        self.update_routing(|routing| routing.global_slot = slot);
    }

    /// Every operand's custody in operand order. The fully borrowed case has
    /// no owned allocation. Callers can inspect custody without decoding it.
    pub fn argument_custody(&self) -> Option<&[ParameterCustody]> {
        if self.argument_custody.is_empty() {
            return None;
        }
        assert_eq!(
            self.argument_custody.len(),
            self.operands.len(),
            "{:?}: argument custody must name every operand",
            self.opcode
        );
        Some(&self.argument_custody)
    }

    pub fn set_argument_custody(&mut self, custody: &[ParameterCustody]) {
        assert_eq!(
            custody.len(),
            self.operands.len(),
            "argument custody must name every operand"
        );
        if custody.contains(&ParameterCustody::Transferred) {
            self.argument_custody = custody.into();
        } else {
            self.clear_argument_custody();
        }
    }

    pub fn clear_argument_custody(&mut self) {
        self.argument_custody = Box::default();
    }

    /// Whether this op carries the flag proof `kind` (HF-1029). Only the
    /// passes the `[[proof]]` table names as producers record a proof, and the
    /// checked build asserts each one at the op with its runtime witness.
    #[inline]
    pub fn has_proof(&self, kind: ProofKind) -> bool {
        self.flags.contains_proof(kind)
    }

    /// Record the flag proof `kind` on this op. Only a pass holding the proof
    /// may call it.
    pub fn mark_proof(&mut self, kind: ProofKind) {
        self.flags.set_proof(kind, true);
    }

    /// Drop a flag proof when a transform invalidates its witness.
    pub fn clear_proof(&mut self, kind: ProofKind) {
        self.flags.set_proof(kind, false);
    }

    /// Whether this operation is also the canonical pending-call/eval-breaker
    /// observation. Ordinary boundaries fuse the poll with CheckException;
    /// generated `finally` arbitration fuses it with the pending-object observer
    /// so exception replacement and context chaining remain on the authored path.
    #[inline]
    pub fn is_async_work_poll(&self) -> bool {
        self.exception_frame
            .as_ref()
            .is_some_and(|metadata| metadata.async_work_poll)
    }

    /// The container this op builds fresh from its operands, when it does:
    /// the typed constructor and the frontend's preserved carrier (a `Copy`
    /// with origin `tuple_new`, `dict_new` or `set_new`) lower alike, so this
    /// is the one recognizer for both spellings (generated:
    /// `fresh_container_rules`, `copy_kind_fresh_container`).
    #[inline]
    pub fn fresh_container(&self) -> Option<FreshContainer<'_>> {
        use super::op_kinds_generated::{
            FreshContainerRule, copy_kind_fresh_container_table, opcode_fresh_container_rule_table,
        };
        if self.results.len() != 1 {
            return None;
        }
        let rule = if self.opcode == OpCode::Copy {
            copy_kind_fresh_container_table(self.origin?)
        } else {
            opcode_fresh_container_rule_table(self.opcode)
        };
        let operands = self.operands.as_slice();
        match rule {
            FreshContainerRule::Tuple => Some(FreshContainer::Tuple(operands)),
            FreshContainerRule::Dict if operands.len().is_multiple_of(2) => {
                Some(FreshContainer::Dict(operands))
            }
            FreshContainerRule::Set => Some(FreshContainer::Set(operands)),
            FreshContainerRule::Dict | FreshContainerRule::None => None,
        }
    }

    /// The exact type proved for this op's result.
    pub fn exact_result_proof(&self) -> Option<TirType> {
        Some(match *self.exact_result.as_deref()? {
            ExactResultProof::I64(_) => TirType::I64,
            ExactResultProof::BigInt => TirType::BigInt,
            ExactResultProof::Bool => TirType::Bool,
            ExactResultProof::F64 => TirType::F64,
            ExactResultProof::Str => TirType::Str,
            ExactResultProof::None => TirType::None,
            ExactResultProof::Class(class) => TirType::Class(class),
            ExactResultProof::List => TirType::List(Box::new(TirType::DynBox)),
            ExactResultProof::Tuple => TirType::Tuple(None),
            ExactResultProof::Dict => {
                TirType::Dict(Box::new(TirType::DynBox), Box::new(TirType::DynBox))
            }
            ExactResultProof::Set => TirType::Set(Box::new(TirType::DynBox)),
        })
    }

    /// Record an exact result proof. Returns false for types outside the exact
    /// solver's domain.
    pub fn mark_exact_result_proof(&mut self, ty: &TirType) -> bool {
        let proof = match ty {
            TirType::I64 => ExactResultProof::I64(self.exact_result_range()),
            TirType::BigInt => ExactResultProof::BigInt,
            TirType::Bool => ExactResultProof::Bool,
            TirType::F64 => ExactResultProof::F64,
            TirType::Str => ExactResultProof::Str,
            TirType::None => ExactResultProof::None,
            TirType::Class(class) => ExactResultProof::Class(*class),
            TirType::List(_) => ExactResultProof::List,
            TirType::Tuple(_) => ExactResultProof::Tuple,
            TirType::Dict(_, _) => ExactResultProof::Dict,
            TirType::Set(_) => ExactResultProof::Set,
            _ => return false,
        };
        match &mut self.exact_result {
            Some(existing) => **existing = proof,
            place @ None => *place = Some(Box::new(proof)),
        }
        true
    }

    pub fn clear_exact_result_proof(&mut self) -> bool {
        self.exact_result.take().is_some()
    }

    /// Copy the exact result proof when rebuilding a producer with the same result.
    pub fn copy_exact_result_proof_from(&mut self, producer: &Self) {
        self.exact_result.clone_from(&producer.exact_result);
    }

    /// The finite interval of an exact integer call result on success.
    /// The caller must still prove that the value is available at its use.
    pub fn exact_result_range(&self) -> Option<super::numeric_facts::IntRange> {
        let ExactResultProof::I64(range) = *self.exact_result.as_deref()? else {
            return None;
        };
        range.filter(|range| range.lo <= range.hi && range.is_bounded())
    }

    pub fn set_exact_result_range(
        &mut self,
        range: Option<super::numeric_facts::IntRange>,
    ) -> bool {
        let Some(ExactResultProof::I64(old)) = self.exact_result.as_deref_mut() else {
            return false;
        };
        let range = range.filter(|range| range.lo <= range.hi && range.is_bounded());
        if *old == range {
            return false;
        }
        *old = range;
        true
    }

    /// Project a call's physical result on its successful continuation. The
    /// exact solver checks the observation and placement before using it.
    pub fn checked_call_result(physical: ValueId, success: ValueId) -> Self {
        Self::new(OpCode::Copy, vec![physical], vec![success])
            .with_flag(TirOpFlag::CheckedCallResult, true)
    }

    pub fn checked_call_result_source(&self) -> Option<ValueId> {
        let [source] = self.operands.as_slice() else {
            return None;
        };
        (self.opcode == OpCode::Copy
            && self.origin.is_none()
            && self.results.len() == 1
            && self.has_flag(TirOpFlag::CheckedCallResult))
        .then_some(*source)
    }

    /// Whether lowering this operation reads the thread's pending-work word:
    /// a poll, or the `AsyncWorkPending` test. A function with such an
    /// operation materializes the word's address once, at entry.
    pub fn reads_pending_work_word(&self) -> bool {
        self.is_async_work_poll() || self.opcode == OpCode::AsyncWorkPending
    }

    /// Whether this operation role can fuse an asynchronous-work poll without
    /// changing its control or value semantics.
    #[inline]
    pub fn can_carry_async_work_poll(&self) -> bool {
        self.opcode == OpCode::CheckException
            || (self.opcode == OpCode::Copy
                && self
                    .origin
                    .is_some_and(crate::OpKind::may_carry_async_work_poll_marker))
    }

    /// Fuse the canonical asynchronous-work poll into this observation.
    /// Returns whether the semantic fact changed.
    pub fn mark_async_work_poll(&mut self) -> bool {
        assert!(
            self.can_carry_async_work_poll(),
            "only an async-work observation carrier may carry the poll marker"
        );
        if self.is_async_work_poll() {
            return false;
        }
        self.exception_frame
            .get_or_insert_with(Box::default)
            .async_work_poll = true;
        if self.opcode == OpCode::CheckException && self.exception_edge_kind().is_none() {
            self.set_exception_edge_kind(super::op_kinds_generated::ExceptionEdgeKind::Origin);
        }
        true
    }

    /// Retire only the asynchronous-work role, preserving the underlying
    /// exception observation, its SSA payload, and its exceptional successor.
    /// Redundant synchronous checks belong to exception-check elimination.
    pub fn clear_async_work_poll(&mut self) -> bool {
        if !self.is_async_work_poll() {
            return false;
        }
        self.set_exception_frame_metadata(ExceptionFrameMetadata {
            async_work_poll: false,
            ..self.exception_frame_metadata()
        });
        true
    }

    /// The register carried by a transparent copy. Repeated operands from
    /// stack-machine lowering must all denote the same value. A preserved
    /// operation with an unknown origin never establishes that identity.
    pub fn copy_value_source(&self) -> Option<ValueId> {
        if self.opcode != OpCode::Copy
            || self.results.len() != 1
            || !copy_kind_is_explicit_no_heap_move(self.origin)
        {
            return None;
        }
        let (&source, rest) = self.operands.split_first()?;
        rest.iter().all(|&id| id == source).then_some(source)
    }

    /// True only for a structural SSA value copy.
    ///
    /// `OpCode::Copy` is also the legacy fallback carrier for SimpleIR
    /// operations that have not yet been promoted into first-class TIR
    /// opcodes. Those carriers keep a typed `origin` and must not be
    /// propagated, hoisted, vectorized, or
    /// otherwise treated as transparent copies.
    #[inline]
    pub fn is_plain_value_copy(&self) -> bool {
        self.opcode == OpCode::Copy
            && self.operands.len() == 1
            && self.results.len() == 1
            && self.origin.is_none()
            && self.name.is_none()
            && self.simple_ir_var.is_none()
            && self.simple_ir_out.is_none()
            && self.simple_ir_results.is_empty()
            && !self.has_definition_facts()
            && self.exception_frame.is_none()
            && !self.has_routing()
            && self.flags.is_empty()
            && self.exact_result.is_none()
            && self.argument_custody.is_empty()
    }

    /// Whether this op only ends Python's custody of its operands (generated
    /// `custody_end_opcodes`). A custody end is not a reader: a value only its
    /// own custody ends name is unobserved, and a pass that retires the value
    /// retires its custody ends with it.
    #[inline]
    pub fn is_custody_end(&self) -> bool {
        super::op_kinds_generated::opcode_is_custody_end_table(self.opcode)
    }

    /// Admit operand and result counts using the same generated schema as
    /// verification and exact result inference. Payload-dependent shapes still
    /// require their instance-specific checks.
    #[inline]
    pub fn has_valid_shape(&self) -> bool {
        super::op_kinds_generated::opcode_accepts_shape(
            self.opcode,
            self.operands.len(),
            self.results.len(),
        )
    }
}

/// Build a representation-matched dead placeholder constant for an SSA edge.
///
/// This is for values that are required to satisfy SSA arity but are proven dead
/// by surrounding control flow before any observation. `I64` and `BigInt` both
/// use `ConstInt(0)` so representation planning sees the same scalar default
/// lane, while reference-like or otherwise dynamic continuations receive
/// `ConstNone`.
pub fn dead_placeholder_const_for_type(ty: &TirType, result: ValueId) -> TirOp {
    match ty {
        TirType::I64 | TirType::BigInt => TirOp::const_int(0, result),
        TirType::Bool => TirOp::const_bool(false, result),
        TirType::F64 => TirOp::const_float(0.0, result),
        TirType::None
        | TirType::Str
        | TirType::Bytes
        | TirType::List(_)
        | TirType::Dict(_, _)
        | TirType::Set(_)
        | TirType::Tuple(_)
        | TirType::Iterator(_)
        | TirType::Box(_)
        | TirType::DynBox
        | TirType::Class(_)
        | TirType::Func(_)
        | TirType::Ptr(_)
        | TirType::Union(_)
        | TirType::Never => TirOp::new(OpCode::ConstNone, Vec::new(), vec![result]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OpKind;

    #[test]
    fn builtin_call_has_one_identity_and_argument_authority() {
        let mut names = TirNameInterner::default();
        let values = [ValueId(0), ValueId(1), ValueId(2)];
        let named = TirOp::new(OpCode::CallBuiltin, vec![], vec![]).with_name(names.intern("len"));
        for count in 0..=3 {
            let call = builtin_call_view(&named, &names, &values[..count]).unwrap();
            assert_eq!(call.named_target(), Some("len"));
            assert_eq!(
                call.arguments,
                &values[..count],
                "named calls keep operand zero"
            );
            assert_eq!(call.wire_kind, crate::OpKind::CallBuiltin);
        }
        let dynamic = TirOp::new(OpCode::CallBuiltin, vec![], vec![]);
        let call = builtin_call_view(&dynamic, &names, &values).unwrap();
        assert_eq!(call.target, BuiltinCallTarget::Dynamic(&values[0]));
        assert_eq!(call.arguments, &values[1..]);
        assert!(builtin_call_view::<ValueId>(&dynamic, &names, &[]).is_none());
        let ordinary = TirOp::new(OpCode::Call, vec![], vec![]);
        assert!(builtin_call_view(&ordinary, &names, &values).is_none());
        for (kind, name) in [
            (crate::OpKind::RangeNew, "range"),
            (crate::OpKind::Print, "print"),
            (crate::OpKind::BuiltinPrint, "print"),
        ] {
            let op = dynamic
                .clone()
                .with_origin(kind)
                .with_name(names.intern(name));
            let call = builtin_call_view(&op, &names, &values).unwrap();
            assert_eq!(call.named_target(), Some(name));
            assert_eq!(call.wire_kind, kind);
            assert_eq!(call.arguments, values);
        }
        let range = dynamic.with_origin(crate::OpKind::RangeNew);
        for count in 0..3 {
            assert!(builtin_call_view(&range, &names, &values[..count]).is_none());
        }
    }

    #[test]
    fn builtin_call_rejects_empty_or_foreign_dispatch_metadata() {
        let mut names = TirNameInterner::default();
        let op = TirOp::new(OpCode::CallBuiltin, vec![], vec![]).with_name(names.intern("len"));
        let operands = [ValueId(1)];
        for malformed in [
            op.clone().with_name(names.intern("")),
            op.with_callee(crate::FunctionId(0)),
        ] {
            assert!(
                builtin_call_view(&malformed, &names, &operands).is_none(),
                "{malformed:?}"
            );
        }
    }

    #[test]
    fn unknown_and_retired_wire_spellings_fail_at_decode() {
        let mut names = TirNameInterner::default();
        for spelling in [
            "unknown",
            "store_init",
            "guarded_field_init",
            "unknown_builtin",
        ] {
            let error =
                serde_json::from_value::<crate::OpKind>(serde_json::json!(spelling)).unwrap_err();
            assert!(error.to_string().contains(spelling));
        }
        let op = TirOp::new(OpCode::CallBuiltin, vec![], vec![]).with_name(names.intern("len"));
        for origin in [crate::OpKind::Print, crate::OpKind::Store] {
            assert!(
                builtin_call_view(&op.clone().with_origin(origin), &names, &[ValueId(1)]).is_none()
            );
        }
    }

    #[test]
    fn length_projection_uses_identity_not_an_annotation() {
        let mut names = TirNameInterner::default();
        let mut op = dead_placeholder_const_for_type(&TirType::I64, ValueId(2));
        op.opcode = OpCode::CallBuiltin;
        op.operands = vec![ValueId(1)];
        op.set_name(Some(names.intern("len")));
        assert_eq!(op.length_argument(), None);
        op.origin = Some(OpKind::Print);
        assert_eq!(op.length_argument(), None);
        op.opcode = OpCode::Copy;
        op.set_name(None);
        op.origin = Some(crate::OpKind::Len);
        assert_eq!(op.length_argument(), Some(ValueId(1)));
        op.results.push(ValueId(3));
        assert_eq!(op.length_argument(), None);
    }

    #[test]
    fn retiring_poll_role_preserves_exception_payload_and_source() {
        let original = TirOp::new(OpCode::CheckException, vec![ValueId(7), ValueId(8)], vec![])
            .with_exception_label(90)
            .with_exception_edge_kind(ExceptionEdgeKind::Origin)
            .with_span((10, 20));
        let mut observation = original.clone();
        assert!(observation.mark_async_work_poll());
        assert!(observation.clear_async_work_poll());
        assert!(!observation.clear_async_work_poll());
        assert_eq!(observation.opcode, original.opcode);
        assert_eq!(observation.dialect, original.dialect);
        assert_eq!(observation.operands, original.operands);
        assert_eq!(observation.results, original.results);
        assert_eq!(observation.exception_label(), Some(90));
        assert_eq!(observation.source_span, original.source_span);
    }

    #[test]
    fn dead_placeholder_constants_match_representation_defaults() {
        for ty in [TirType::I64, TirType::BigInt] {
            let op = dead_placeholder_const_for_type(&ty, ValueId(7));
            assert_eq!(op.opcode, OpCode::ConstInt);
            assert_eq!(op.payload.int_value(), Some(0));
            assert_eq!(op.results, vec![ValueId(7)]);
        }

        let bool_op = dead_placeholder_const_for_type(&TirType::Bool, ValueId(8));
        assert_eq!(bool_op.opcode, OpCode::ConstBool);
        assert_eq!(bool_op.payload.bool_value(), Some(false));

        let float_op = dead_placeholder_const_for_type(&TirType::F64, ValueId(9));
        assert_eq!(float_op.opcode, OpCode::ConstFloat);
        assert_eq!(float_op.payload, OpPayload::float(0.0));

        let dynbox_op = dead_placeholder_const_for_type(&TirType::DynBox, ValueId(10));
        assert_eq!(dynbox_op.opcode, OpCode::ConstNone);
        assert!(dynbox_op.payload.is_none());
    }

    #[test]
    fn inherit_source_from_copies_source_op_index() {
        let mut source = dead_placeholder_const_for_type(&TirType::DynBox, ValueId(1));
        source.set_source_op_index(37);
        let mut replacement = dead_placeholder_const_for_type(&TirType::DynBox, ValueId(2));

        replacement.inherit_source_from(&source);

        assert_eq!(replacement.source_op_index(), Some(37));
    }

    #[test]
    fn plain_slot_store_requires_complete_direct_offset_contract() {
        let mut op = dead_placeholder_const_for_type(&TirType::DynBox, ValueId(2));
        op.opcode = OpCode::StoreAttr;
        op.operands = vec![ValueId(0), ValueId(1)];
        op.results.clear();
        op.origin = Some(OpKind::Store);
        op.payload = OpPayload::FieldOffset(8);
        assert_eq!(op.plain_typed_slot_store(), Some((ValueId(0), 8)));
        op.payload = OpPayload::None;
        assert_eq!(op.plain_typed_slot_store(), None);
        op.payload = OpPayload::FieldOffset(-1);
        assert_eq!(op.plain_typed_slot_store(), None);
        op.payload = OpPayload::FieldOffset(0);
        for kind in [
            crate::OpKind::GuardedFieldSet,
            crate::OpKind::SetAttrGenericPtr,
            crate::OpKind::Add,
        ] {
            op.origin = Some(kind);
            assert_eq!(op.plain_typed_slot_store(), None);
        }
        op.origin = Some(OpKind::Store);
        op.operands.push(ValueId(3));
        assert_eq!(op.plain_typed_slot_store(), None);
        op.operands.pop();
        op.results.push(ValueId(4));
        assert_eq!(
            op.plain_typed_slot_store(),
            None,
            "a result-producing StoreAttr is not the statement-only slot store"
        );
    }

    #[test]
    fn plain_slot_store_rejects_generic_origins() {
        let mut op = dead_placeholder_const_for_type(&TirType::DynBox, ValueId(2));
        op.opcode = OpCode::StoreAttr;
        op.operands = vec![ValueId(0), ValueId(1)];
        op.results.clear();
        op.payload = OpPayload::FieldOffset(8);

        op.origin = Some(OpKind::Store);
        assert_eq!(op.plain_typed_slot_store(), Some((ValueId(0), 8)));
        for kind in [crate::OpKind::GuardedFieldSet, crate::OpKind::SetAttr] {
            op.origin = Some(kind);
            assert_eq!(op.plain_typed_slot_store(), None);
        }
    }

    #[test]
    fn plain_slot_load_requires_complete_direct_offset_contract() {
        let mut op = dead_placeholder_const_for_type(&TirType::DynBox, ValueId(1));
        op.opcode = OpCode::LoadAttr;
        op.operands = vec![ValueId(0)];
        op.results = vec![ValueId(1)];
        op.origin = Some(OpKind::Load);
        op.payload = OpPayload::FieldOffset(8);
        assert_eq!(op.plain_typed_slot_load(), Some((ValueId(0), 8)));

        op.payload = OpPayload::None;
        assert_eq!(op.plain_typed_slot_load(), None);
        op.payload = OpPayload::FieldOffset(-1);
        assert_eq!(op.plain_typed_slot_load(), None);
        op.payload = OpPayload::FieldOffset(0);
        for kind in [
            crate::OpKind::GuardedFieldGet,
            crate::OpKind::GetAttr,
            crate::OpKind::Add,
        ] {
            op.origin = Some(kind);
            assert_eq!(op.plain_typed_slot_load(), None);
        }

        op.origin = Some(OpKind::Load);
        op.operands.push(ValueId(2));
        assert_eq!(op.plain_typed_slot_load(), None);
        op.operands.pop();
        op.results.clear();
        assert_eq!(op.plain_typed_slot_load(), None);
    }
}
