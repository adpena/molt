# RC Ownership & Drop Insertion Substrate (Design 20)

> 2026-11-21 status: the Luau and Rust-source targets and the direct WASM backend named in this
> design are deleted. Shipped backends are Cranelift and LLVM; WASM builds through LLVM wasm32.
> Current authorities: `docs/design/foundation/call_anatomy.md` and `78_whole_program_type_flow.md`.


**Document status**: Implemented ownership model with historical activation notes;
current consolidation changes still require source-bound target execution.
**Scope**: All refcounting backends — native/Cranelift, LLVM, WASM. Luau is GC-managed (no-op). This is a complete structural arc, not a partial fix.

---

## Original problem and design rationale

This section records the pre-insertion failure that motivated the design, not
the current activation state. Current ownership contracts follow in section 1;
pipeline admission belongs to `tir/pass_manager.rs` and executable proof receipts.

Every expression-result heap object created in a molt-compiled function is allocated with `ref_count = 1` (`object/mod.rs:1228` for `alloc_object`, `:1155` for `alloc_object_zeroed`) and **never decremented**. The runtime's `dec_ref` machinery, the TIR `DecRef` opcode, and the `molt_dec_ref_obj` C-ABI function all exist and are correct in isolation; what is missing is the compiler pass that *inserts* `DecRef` ops for expression temporaries in the first place.

The consequence is a whole-program memory leak on every refcounting backend. The evidence is unambiguous:

- 1M-iteration BigInt accumulator loop: 3,000,635 allocations, 0 deallocations, 297 MB RSS at exit, current_rss == peak_rss (the dealloc path of `dec_ref_ptr` at `object/mod.rs:1812` never fires for expression temps).
- 30M-iteration string concat: OOM at 512 MB cap.
- The native-backend `function_compiler.rs` contains a partial per-loop-variable dec-ref heuristic (lines 3566-3628) that fires only on loop-body variable *reassignment*, guarded by an ad-hoc exclusion list (`rc_skip_dec`). This handles `a = b = ...` reassignment within loops but is not an ownership model: it is a symptom-suppressor for one narrow shape and is invisible to the TIR pipeline.

The fix is a first-class **TIR-level `DropInsertion` pass** that runs post-optimization and emits `DecRef` ops at every value's last use, with representation-aware filtering (raw scalar lanes carry no refcount), exception-edge correctness (a value live on both the normal and exception successor must be dropped on each path exactly once), loop-carried ownership (phi-joined owned values must be dropped at the loop exit, not on back-edge), and suspension-point survival (generator/async frames own their live values across yields). After insertion, the existing `refcount_elim` pass (tir/passes/refcount_elim.rs) handles elision.

**Performance contract**: the raw scalar lane (checked_int_loops fast loop, RawI64Safe accumulators) adds zero DecRef ops. The overhead on hot boxed-int loops is one `molt_dec_ref_obj` call per dead temp, which the elim pass and borrow inference can reduce to zero when the value is never heap-exposed. The expected steady-state cost on `bench_sum` is zero (fast loop carries RawI64Safe); on `bench_fib` it is one inlined tag-check + branch per iteration (the intermediate BigInt temp).

---

## 1. Ownership Model Specification

### 1.1 Fundamental Invariant

Every operation that returns a new heap reference returns it with `ref_count += 1` relative to the caller's view. This is CPython's convention and molt's runtime implements it consistently: `molt_add`, `molt_mul`, string concat, `alloc_object`, `alloc_list`, `bigint_bits`, all return *owned* references. A callee borrows its arguments unless its declared parameter custody takes them over (§1.6). This means:

- **Owned**: the current SSA value-holder is responsible for exactly one dec-ref before it goes out of scope.
- **Borrowed**: the value was not newly allocated by this operation and the holder has no dec-ref obligation unless it inc-refs first.

Runtime cache initialization transfers one owned reference to the cache slot;
both initial publication and later internal lookups return a **borrowed** handle
(`molt-runtime-core::cached_handle::get_or_init`, reached through
`init_atomic_bits`). A direct Python-callable cached result retains a separate
caller reference through `state::cache::retain_cached_result`. This covers the
operator getter classes, importlib ModuleSpec/compiled loader and functools
keyword marker. A bootstrap dictionary or tuple instead retains its borrowed
inputs through the container publication itself; its construction does not
consume the cache anchor. Releasing module aliases, collecting cycles and
retiring a runtime must therefore release only those owners actually held;
GC roots, immortal flags and shutdown ordering cannot replace a missing retain.

### 1.2 Ownership Table by OpCode

The following table specifies the ownership state of the **result** of each major opcode class, and the ownership treatment of its **operands** (borrow = no transfer, takes-ownership = decrefs its argument internally).

| OpCode class | Result | Operands |
|---|---|---|
| `Add`, `Sub`, `Mul`, `Div`, `FloorDiv`, `Mod`, `Pow`, `Neg`, `Pos`, `InplaceAdd`, `InplaceSub`, `InplaceMul` | Owned (fresh allocation when BigInt/str result) | Borrowed |
| `CheckedAdd`, `CheckedMul` | Checked raw i64 result (RawI64FullDeopt) plus Bool overflow slot; no heap | Borrowed |
| `Eq`, `Ne`, `Lt`, `Le`, `Gt`, `Ge` | Owned when a rich-comparison callback returns a heap object; exact primitive comparisons return Bool | Borrowed |
| `Is`, `IsNot`, `In`, `NotIn`, `Not`, `Bool` | Bool result, no heap obligation; truth/containment callbacks can still have effects or raise | Borrowed |
| `BitAnd`, `BitOr`, `BitXor`, `BitNot`, `Shl`, `Shr` | Owned (BigInt result possible) | Borrowed |
| `And`, `Or` | Selected operand, not necessarily Bool; retain its owned result obligation when heap-backed | Borrowed |
| `Alloc`, `ObjectNewBound` | Owned (heap-allocated, rc=1) | N/A |
| `StackAlloc` | Unsupported boxed raw-stack contract; rejected at target admission | N/A |
| `Free` | None | Explicit raw-storage release; refcount elimination never substitutes it for observable object destruction |
| `LoadAttr`, `Index`, `ModuleGetAttr`, `ModuleImportFrom`, `ModuleGetGlobal`, `ModuleGetName`, `ModuleCacheGet` | Owned (runtime ops inc-ref before returning) | Borrowed |
| `StoreAttr`, `StoreIndex`, `ModuleSetAttr`, `ModuleCacheSet` | None | Borrowed (the container inc-refs the value it stores; the caller keeps its own ref) |
| `DelAttr`, `DelIndex`, `ModuleDelGlobal`, `ModuleDelGlobalIfPresent`, `ModuleCacheDel` | None | Borrowed |
| `Call`, `CallMethod`, `CallBuiltin` | Owned | Borrowed, except operands whose typed custody is `Transferred`: the call adopts them (§1.6) |
| `Import`, `ImportFrom`, `ModuleImportFrom` | Owned | Borrowed |
| `BuildList`, `BuildDict`, `BuildTuple`, `BuildSet`, `BuildSlice` | Owned | Elements are *inc-ref'd by the container*; the builder still holds its own ref and must dec-ref |
| `GetIter`, `IterNext`, `IterNextUnboxed`, `ForIter` | Owned (new iterator or next-value allocation) | Borrowed |
| `AllocTask`, `StateSwitch`, `StateTransition`, `StateYield` | Varies (see §1.3 generators) | Borrowed |
| `ClosureLoad` | Owned (runtime inc-refs before returning) | Borrowed |
| `ClosureStore` | None | Borrowed (cell inc-refs the stored value) |
| `Yield`, `YieldFrom` | None (sends value out) | Borrows arg — but see §1.3 |
| `Raise` | None | Borrowed (exception system takes ownership) |
| `CheckException`, `ExceptionPending` | Inline bool, no RC | Borrowed |
| `ConstInt` | Raw/inline when represented without a heap; owned when materialized as an out-of-inline-range integer | N/A |
| `ConstFloat`, `ConstBool`, `ConstNone` | Inline (no heap) | N/A |
| `ConstStr`, `ConstBytes`, `ConstBigInt` | Owned (materialized at entry; see §1.4) | N/A |
| `Copy` | Borrowed alias (same bits, no new ref); an owned alias (`binding_alias`) holds a reference of its own, which its lowering retains | Borrowed |
| `BoxVal` | Owned (allocs if needed) | Borrowed |
| `UnboxVal` | Raw scalar (no heap obligation), or independently owned heap result | Borrowed; never implicitly consumes the operand |
| `TypeGuard` | Borrowed alias | Borrowed |
| `IncRef` | None | Owned-now (op increments the ref; result remains a borrowed alias but is now safe to hold across a barrier) |
| `DecRef` | None | Releases ownership |
| `OrdAt` | Inline i64 (no heap) | Borrowed |
| `WarnStderr` | None | Borrowed |
| `ScfIf`, `ScfFor`, `ScfWhile`, `ScfYield` | Varies by region | Borrowed |

Equal values are not equal owners. A pass that rewrites an operation into a
`Copy` of an equal value (value numbering, load forwarding, an algebraic
identity, tuple scalarization, generator frame promotion) keeps the owner the
result had, through one authority, `ownership_lattice_min::Replacements`. A
GVN replacement of two unbound heap code literals is the narrow exception:
the generated literal payload key and dominance proof permit one immutable
literal root, and the terminal drop pass releases its alias class at last use.
Either producer's `bound_local` provenance preserves the ordinary independent
owner rule. The existing string-keyed provenance remains debt; this rule adds
no new attribute or second lifetime oracle. A
replaced result keeps an owner only where its operation's result contract gave
it one, by the eligibility DropInsertion reads: the result was its own alias
root, and not the result of a `Copy` whose lowering mints no reference (a
borrowed getter, an inert marker). Such a result, when read and a heap
reference, becomes an owned alias (`binding_alias`) of the equal value, and
keeps the replaced producer's `bound_local` provenance. Each name then keeps
its own reference and its own boundary: a `del`, a rebinding or a frame clear
of one never ends the other's, and DropInsertion never merges or deduplicates
releases. A raw carrier holds no reference, by the raw facts DropInsertion
itself reads, and a `TypeGuard` result forwards its operand's, so their copies
stay transparent. An operation can also hold a reference that no result
names: an elided generator frame holds each argument and each value stored
in a slot, so a fused parameter slot or slot store is an owned alias of its
value. The inliner's parameter bindings and return captures build their
owned aliases through the same authority (§1.6).

### 1.3 Generator and Async Suspension Points

Each generator/coroutine poll invocation has its own SSA owners. Terminal
DropInsertion normalizes `StateYield` and `StateTransition` into explicit state
writes, polling, branches, wait registration, and ordinary `Return` exits. A
yield transfers its result to the caller; a pending wait transfers the poll
sentinel. Invocation-local references end on these exits through ordinary
ownership analysis.

Persistence belongs to `ClosureStore`/`ClosureLoad` and runtime frame teardown.
Storing a value gives the frame its own reference; loading produces an
invocation-local owner. Merely retaining an SSA value before suspension cannot
make it available in another invocation. There is no implicit retain-before-
yield rule or backend suspension cleanup lane. High-level `Yield`/`YieldFrom`
must be lowered before terminal ownership and are rejected if they survive.

Suspension and callback boundaries remain alias-analysis RC barriers. Any
future elimination must prove the frame and invocation references separately,
including close, throw, exceptions, and observable finalizer reentry.

### 1.4 Constant String/Bytes/BigInt Materialization

Every dynamic `ConstStr`, `ConstBytes`, `ConstBigInt`, or boxed out-of-inline-range integer constant produces one owned result. Allocation reuse does not change this obligation. The runtime's bounded data-segment caches own separate ordinary references; lookup returns a retained result and eviction releases only the cache's reference. Literal caching does not make arbitrary payloads immortal.

Native lowering materializes one frame-owned anchor per unique kind/payload at entry. Each executed literal operation retains an independent result from that anchor, including repeated producers and loop iterations. TIR drops (or native tracking when TIR has not inserted drops) release those results normally; literal names have no cleanup exemption. Module-name fast paths may borrow an anchor directly while the invocation is live. The shared return block releases each unique anchor once on normal, exceptional, and suspension exits. Recursion-guard failures must join that block rather than returning through a private epilogue. An escaped or returned result owns its own reference and survives anchor teardown.

Each backend must preserve the same constructor/anchor/result distinction. Strings and bytes use distinct constructors and result kinds. Deduplication, scalar replacement, and future constant-pool optimizations must preserve this ownership contract rather than relying on immortality to hide unbalanced releases.

Generic WASM lowering follows the same finite frame-anchor protocol on plain,
jumpful, and stateful bodies. Every dynamic literal site retains its result;
all return, suspension, tail-call, and throw exits release the anchors. Full-i64
integers outside the inline window are materialized without truncation, and
equivalent integer/bigint payloads share one anchor.

WASM LIR also owns physical boxes introduced at borrowed runtime-argument
boundaries. Operation scopes initialize scratch owners on every dynamic entry,
materialize only executed branches, reuse one box for repeated uses of the same
SSA value, and release temporaries after the consumer. Allocation failure skips
dependent work and merges defined failure results before the existing IR
exception edge; it does not return through a private function epilogue. Explicit
boxing and returns transfer their newly materialized owner, while selected
boolean results retain the chosen value. Refcount operations on raw scalars are
no-ops and never allocate.

LIR block-argument transfers execute only on the selected edge and are parallel
copies: all source carriers are read before any destination is written. They
neither box nor alter reference counts. WASM control labels identify forward
destinations and natural-loop headers, using the shared TIR graph analysis;
block numbering and reverse-postorder offsets do not define branch depths.
This preserves loop-carried owners, entry initialization, and operation-scope
cleanup across conditional, switch, backedge, and nested-loop transfers.
Malformed edge payloads and irreducible multi-entry cycles are diagnosed before
emission rather than silently dispatched through a second control-flow lane.

`BoxVal` and `UnboxVal` are not transparent ownership aliases. Boxing an already
boxed heap value retains an independent result; boxing a raw full-width integer
transfers its fresh materialization. Unboxing is a typed representation
extraction, not a Python conversion: scalar results have no heap obligation,
whereas heap results retain their own reference. Integer extraction preserves
all 64 bits, using the inline payload path or the existing runtime extractor
for heap integers. The boxed WASM entry ABI shares that extractor; a raw-i64
carrier does not imply an inline-47 input. Boolean and float extraction use their
actual raw carriers. SimpleIR transports boxed values, so both operations project
to `binding_alias` with independent drop obligations. Scalar type annotations
alone do not exempt projected results from those obligations.
Removing a box/unbox pair requires an instance-level proof that boxing cannot
allocate or throw; an integer annotation alone does not prove the inline range.
Likewise, instruction-only peepholes cannot replace floating add-zero or
multiply-one with a copy: signed-zero results and signaling-NaN quieting are
observable. Typed exact-integer identities remain owned by the shared optimizer;
backend emission does not imply permission to relax floating-point semantics.

An activation binding and an evaluated expression are different owners. The
source binding analysis records reads by lexical slot while evaluating the
current statement. A later store/delete to that slot marks those reads for
capture; callback effects also require capture where PEP 667 permits live frame
writes. These are conservative, source-ordered facts from the existing binding
walk, not a second syntax scan. Lowering captures only actual borrowed slot
values with `BINDING_ALIAS`; cell, namespace and heap-producing reads already own
their results. Transparent expression joins preserve the borrowed-storage fact.
Return evaluation captures a borrowed result before finally/with cleanup and
frame teardown, including implicit expression returns. Assignment expressions
likewise retain an independent result before publishing their binding, since
publication may release a displaced value and reenter Python. DropInsertion
then plans the independent expression owner; it
must neither postpone the slot's explicit release nor reuse a released slot as
the expression's reference. Stable ordinary reads remain borrowed.

Sequence builders have one ownership protocol: append borrows its input,
reserves capacity, then retains a successfully stored element. Its i32 status
is zero on success and nonzero with a pending exception on failure. The builder
owns every stored element, including on partial-construction teardown. The
single list/tuple finish consumes the builder on either outcome and transfers
its element owners to the completed container on success. Callers must stop at
the first failed append, release the partial builder, and preserve the enclosing
exception route. There is no separate borrowed-storage/owned-storage finish
API. Dictionary/set construction owns the real aggregate directly; the old
scratch-builder APIs and heap kinds are removed, with their numeric IDs retired
without renumbering survivors. Construction and conversion preserve their
aggregate owner until commit, and release it on any mutation or iteration
failure; a returned failure sentinel must not overwrite that owner.
Dictionary, set, and frozenset constructors share a raw `u64`/`usize` capacity
ABI; the count is never a boxed `MoltObject`. Sequence-builder capacity remains
boxed under its separate ABI.
Node, browser, and generated host adapters share integer admission and ownership
transactions in `wasm/runtime_lifecycle.js`. Host integers must be exact signed
i64 inputs; the runtime alone chooses inline or heap encoding. Arguments are
acquired progressively and released in reverse order, including partial
conversion failure. List elements and sequence-builder capacity boxes remain
temporary borrowed inputs. Cleanup failures retain the original error as their
cause rather than replacing it, and failed cleanup releases an otherwise
unpublished return owner.

Fallible construction is part of that contract: every valid outparam has a defined `None` result on failure and a pending exception. Native initializes all anchor slots and frame-entry custody before its first constructor, then routes any failed constructor to the shared return without executing the function body. Partial initialization releases only successfully constructed anchors; untouched `None` slots are safe no-ops. No cleanup path may read an unwritten outparam or publish a failed construction as a successful literal.

The generated opcode authority classifies admitted str, bytes and int literals
as pure with fixed-size allocation. Their size is known at compile time.
An allocation failure ends the process under the verified subset's allocation
contract. Both source frontends emit the literal without a Python exception
poll. DCE can remove an unused literal (HF-846), and GVN can reuse a dominated
equal literal through its generated payload key and ownership replacements.
Independent Python bindings keep their own references.

An operation that can raise a Python exception still transfers through the
current handler. Check elision for those operations requires
a proven-clean fallthrough across non-throwing operations, not merely one
non-throwing immediate predecessor; joins, unknown operations and polling remain
barriers. Backend-synthesized names have temporary ownership: guard construction,
skip the dependent call on failure, release once after borrowing on success,
and preserve the enclosing operation's exception/cleanup routing.

### 1.5 Runtime Call Convention Table

Object pointer carriers contain unsigned 48-bit addresses. The runtime and every
backend recover them without sign extension; bit 47 is an address bit, not a sign.
Boxing rejects wider addresses in every profile. Target pointer-width checks and
caller-owned storage lifetime remain independent requirements, including for
`molt_object_init_stack`; scoped storage is not restricted to low-half addresses.

The following summarizes the C-ABI that generated code and the runtime both commit to. This table is the contract; both sides must honor it:

| Call site | Args | Return |
|---|---|---|
| `molt_add(a, b)` through `molt_mod(a, b)` | Borrowed (caller keeps refs) | Owned (+1 ref to caller) |
| `molt_inc_ref_obj(bits)` | Takes bits by value, no ownership change to caller (caller still owns) | void |
| `molt_dec_ref_obj(bits)` | Releases one reference to `bits`; may free | void |
| `molt_get_attr_name(obj, name)` | Borrowed | Owned |
| `molt_store_attr_name(obj, name, val)` | Borrowed | void |
| `molt_object_new_bound(class_bits)` | Borrowed (instance retains class) | Owned |
| `molt_object_init_stack(storage, class_bits, payload_size)` (unsafe runtime API, not a compiler opcode) | Caller proves backing (inline class word, GC head, header and payload) outlives every owner; borrowed class | Owned; runtime validates stable class lifetime before touching caller storage |
| Compiled function call `f(a, b, ...)` | Per parameter custody (§1.6): borrowed `+0`, or transferred `+1` that the call adopts | Owned |
| `molt_iter_next(iter)` | Borrowed iterator | Owned `(value, done)` carrier; its item is borrowed while that carrier lives |
| `molt_iter_next_unboxed(iter, value_out)` | Borrowed iterator; writable result slot | False transfers one owned item; true means exhaustion; a pending error leaves a defined `None` result |
| Generator `_poll(frame, send_val)` | Borrowed | Owned |

SSA removes the caller's materialized iterator carrier only when its two exact
projections cannot escape and the done-false edge proves item validity. A plain
pending-error check uses the existing authored exception edge: its handler
abandons the step and must not receive the pair. Callback-bearing eval-breaker
polls and suspension/resume edges remain barriers before the done guard. This
follows [MLIR's SSA block-argument model](https://mlir.llvm.org/docs/LangRef/#blocks)
and [CPython 3.12's `FOR_ITER` error/item distinction](https://github.com/python/cpython/blob/v3.12.15/Python/bytecodes.c).
Removing caller projections does not remove a generator's internal poll/frame
carrier; the typed suspension-state migration owns that separate allocation
under HF-229. Native iterator caches also retain their own lifetime contract.

Runtime iterator consumers share `molt-runtime-core::iter_next_owned`, the owned
projection of `molt_iter_next_unboxed`. Runtime `OwnedIterator`, `functools.reduce`,
and both compiled itertools profiles use this transport. A pending exception
stops advancement; successful items transfer one owner, and exhaustion/error
payloads, skipped items, callback results and partial collections are released.
No consumer borrows an item from an unreleased tuple carrier to simulate ownership.
The adapter borrows an `OwnedRuntimeValue` for its iterator: callers pin captured
field handles once for their whole operation, including every repeated advance
and reentrant field retirement. Runtime `OwnedIterator` passes its existing
owner, so the adapter adds no per-item iterator retain/release transaction.

`RuntimeValueOwner` is a transparent one-word handle with a static release
policy and `PhantomData<&PyToken>`: the GIL token constrains lifetime and thread
affinity without adding a pointer to each collected item. The runtime GIL token embeds
the zero-sized core token at both native and WASM `GilGuard::token` boundaries
and exposes a safe borrowed `core_token`; runtime consumers never synthesize
custody per item. Its borrowed bits slice does
not allocate or retain; `into_bits` transfers the guard's reference to a result
or field. `OwnedRuntimeValue` uses ordinary reference release: a native
deallocator observes the current exception and must preserve it, as in CPython.
The foreign retirement boundary completes native-to-runtime error custody before
the caller resumes. `ProtectedRuntimeValue` is reserved for explicitly classified
suppression or projection transactions using `errors::with_preserved_error`;
those transactions detach and restore both channels, including an empty state.
Static policy selection adds no owner payload or per-release dynamic branch.
The same policy applies to ordinary scope exit, early return and unwind. A
reference borrowed from a container can become the last owner if a callback
removes the container's edge; borrowing does not justify protected release.
Compiler refcount operations retain their existing effect and custody contracts.

Mutable iterator fields publish their new state and acquire any caller result
reference before releasing displaced owners. Callback operands remain owned
across reentry. Presence is a separate phase fact, never a raw-zero test on a
Python value: `+0.0` has zero bits. Accumulate moves its initial owner into total
before yielding, while omitted initial and explicit `None` mean absence.
Groupby owns its target, current key/value and grouper edges separately; its
current-grouper identity is non-owning, compared only, and invalidated on parent
advance. Groupby revalidates current-value presence and exhaustion after
comparison, truth conversion and operand release; groupers also revalidate
active identity after input callbacks before transferring any current field.
GC traversal and detach enumerate the actual field owners, not borrowed
sentinels or comparison-only identities.

### 1.6 Parameter and Operand Custody

A callable declares, per parameter, who holds the argument's reference
(`ParameterCustody`, projected into TIR as the `parameter_custody` function
attr). The frontend declares it; no pass infers it from names, type hints or a
callee lookup.

- A `Borrowed` parameter arrives `+0`: the caller keeps its reference and the
  callee never releases it. Closure and activation-transport parameters stay
  borrowed.
- A `Transferred` parameter arrives `+1`, owned by the activation. It is a
  Python frame binding, never released at its last SSA read. A framed body
  stores it into its frame home at entry: the store consumes it, and the home
  releases it at the next store, a `del` or the frame's exit (see Frame homes
  below). An exceptional exit before that store releases it there. Otherwise
  it is released at its `CustodyEnd` (exit, rebind, `del`), by lexical custody
  before each `Return` that does not return it, and by landings on exceptional
  exits.
- A return evaluates its expression before frame teardown starts, as CPython's
  `LOAD_FAST` precedes its frame clear: a teardown release can run a finalizer
  that observes the frame or rebinds the returned binding. Where such a release
  can precede the return, the frontend returns an owned capture
  (`binding_alias`) taken before it, and the exit releases every binding.
  Otherwise the returned binding moves its own `+1`. Reading a binding after
  its own release is malformed IR, which no pass repairs.
- An inlined call keeps this contract (`inliner/activation.rs`). A parameter
  the activation owns binds to an owned `binding_alias` of its argument: every
  `Transferred` parameter, and a `Borrowed` one whose argument the caller
  could otherwise release inside the body. Each exit runs the frame clear that
  DropInsertion plans for the callee's own `Return`, then releases the borrowed
  bindings, as the caller releases a borrowed argument after the call. A
  return that names a frame binding returns an owned capture taken first. A
  raw argument binds directly, and so does a `Borrowed` parameter's argument
  that outlives the call anyway: a caller parameter or a value the caller reads
  later. A callee that releases a `Borrowed` parameter other than by `del` is
  not inlined (`InlineWhyNot::UnownedParameterRelease`).

Every source-level Python call instruction adopts its arguments, as CPython's
CALL moves its stack references into the callee whatever the callee is. That
covers direct, guarded, dynamic and method calls (the `argument_custody` op
attr). Expanded calls convey their arguments through the CallArgs builder that
`call_bind` adopts. The callable follows the call form:
- An ordinary call (CALL) adopts its callable. The invocation releases an
  adopted bound method before its callee runs, so a temporary receiver lives
  only in the callee's `self`, while a stored bound method keeps its receiver.
- An expanded call (CPython's `CALL_FUNCTION_EX`, the builder's `Expanded`
  call form) borrows its callable through the invocation.

A raw direct call carries exactly its target's parameter custody. Runtime helper
calls, builtins, FFI, calls the compiler synthesizes (megafunction chunk calls)
and runtime-originated invocations stay borrowed: they carry no custody.

The instruction owns adopted references on both continuations, whether or not
the callee runs. `op_transferred_operands` is the one taking query. It tells an
operand that a generated consume row or `Consumed` opcode operand consumes
from one that a source call adopts by its typed custody. A consumed operand
whose operation produces a generated binding view is a `BindingStore`:
the home becomes the binding's owner. Generic consumption, such as freeing a
CallArgs builder, leaves any Python binding of that operand intact.
For each taking position,
DropInsertion does one of two things (`drop_insertion/transfers.rs`):
- it moves a dead owner's own `+1` into the first position that names it. A
  binding store must move an existing lexical owner, since its home becomes
  the binding's owner. Adoption and generic consumption retain a lexical
  owner's reference, since they leave the binding bound. A moved root's name
  retires at the op, so no later release names it;
- otherwise it retains one right before the op. So `f(x, x)` owes two, and a
  temporary read again after its store keeps its own reference to that read.

A Python binding owner that cannot move into its home is malformed producer
IR. DropInsertion rejects stale cached reads, old explicit releases, and
deferred named owners that would otherwise leave a second owner behind.
Statement-held expression temporaries (including walrus and chained
assignments), owned captures, borrowed parameters, and binding views can
legitimately retain independent references across a store. `CustodyEnd` on
a binding view is also rejected: clearing its owning home implements `del`.

An explicit physical `DecRef` proves a reference's release boundary; it does
not establish Python binding custody. A handler MatchRef, for example, stays
owned by its exception region when `except ... as name` stores the object in a
home. The home receives its own reference and remains valid after the region
releases the MatchRef. The same rule applies to explicitly released expression
captures, including references carried through joins. `PythonLifetimeFacts`
records positive binding provenance from transferred parameters, `bound_local`
stores and source deletion/rebinding boundaries. A finalizer on a stored value
never makes a compiler slot a binding (HF-1054). It captures source boundaries before `CustodyEnd` normalizes to
`DecRef`, then refreshes the physical release projection after normalization.
Both binding provenance and boundary-held references follow the existing
`PointAvailability` move graph. Release placement still consumes the complete
boundary-held set; the store assertion consumes only actual binding provenance.
Failure diagnostics report the producer/source index and the provenance seed
that carried binding custody to the rejected store.

"Dead" is read from the same last-read projection that places last-use
releases. A raw carrier holds no reference: boxing it at the call boundary
transfers any fresh reference the boxing allocates, and the caller neither
retains nor releases it.

Frame homes (frame-slot custody). A synchronous Python frame's homes own its
bindings. A home store (`frame_home_store`, `frame_home_cell`,
`frame_home_private_cell`) consumes its operand. Its result, like a home
load's, is a binding view (generated `classifier_binding_view`): the object
the home holds, with no reference of its own, valid until the next write to
its slot. `OwnershipRootFacts` never releases a view, nor a block argument
that every binding arc passes a view (`binding_view_roots`, joined around
loops); an operation that takes a view receives a retained reference. Any
other input keeps a join an owner. The frontend reads a view only where no
write to its slot can have run since the view was produced, the store's own
release of the binding it displaced included, and otherwise loads the home
again. The frame's exit ends every view, and DropInsertion refuses a body
that reads one after it (`view_lifetime.rs`). A write through a frame proxy
(PEP 667) differs by target: for 3.13 the runtime releases the displaced
value during the write; from 3.14 the frame object keeps it until the frame
clears (`molt-runtime` `builtins/frames/bindings.rs:1421-1450`,
`Displacement`). Such a write can happen in any operation that runs Python
and in a finalizer of a release that DropInsertion places later. So a pass
that moves a read of a view takes an owner (`Replacements::record_held`) and
does not search for the writes. A `Return`'s publication retain sits at the terminator, after the
frame's exit has released the homes, so a returned binding is the frontend's
owned capture (`binding_alias`), taken before the exit. A body with an
`Inherited` context has no exit, and its caller's frame still owns the home, so
its view is fresh at the `Return`. The view has no reference to give, and the
same capture is required. DropInsertion refuses
a heap view that reaches a `Return` rather than emit that retain: no verifier
after it knows views, and the SimpleIR frame-lifecycle rule checks only that
`trace_exit` immediately precedes the return. Home accesses are impure: value
numbering, load forwarding and copy propagation never merge, forward or fold
one.

The generated scalar-forwarding contract separately preserves a plain
`frame_home_store` result's exact mathematical scalar value from operand zero.
The same contract forwards an already-proven scalar across `binding_alias`.
That operation still mints its own droppable reference; mathematical-value
forwarding never makes it a transparent alias or merges its ownership root.
The store returns the saved operand view after publishing it and releasing the
displaced binding; it does not reread a finalizer's replacement. Exact scalar
provenance, ranges, recurrences and physical representation consume this fact.
The numeric resolver admits effectful edges only for proven exact scalars, so it
cannot transport a mutable container's pre-release length. Home loads remain
unknown. The operation still publishes, can allocate and invoke Python, consumes
its operand, and returns a borrowed view; alias analysis and copy propagation
retain their narrower predicates. This follows the separation between value
propagation and other effects in LLVM's
[`returned` parameter attribute](https://llvm.org/docs/LangRef.html#parameter-attributes)
and MLIR's
[integer range inference interface](https://mlir.llvm.org/doxygen/InferIntRangeInterface_8h_source.html).
The additional exact-scalar query is compile-time analysis over existing SSA;
it adds no runtime guards, allocations, locks or calls. Existing range and
overflow proofs still decide whether an integer can use a raw carrier.

The physical-carrier closure additionally constrains a full-width binding view
when an emitted use observes its boxed object. Its store must publish one
persistent box; separately boxing a temporary at each use changes identity and
moves allocation failure out of the store's authored exception region. Shared
alias roots and executable ordinary/handler phi inputs carry that demand.
Removing a raw carrier also invalidates operand-dependent results, including
inline-safe masks and forwarding copies: their mathematical range stays valid,
but a boxed lowering result cannot inhabit a raw slot. Native projection must
not recreate an integer carrier after this closure.
One exhaustive `OpCode` use policy owns both observation and result-dependency
requirements, so a new opcode cannot silently bypass this physical contract.

Checked arithmetic, scalar comparisons and integer truthiness consume raw
operands without boxing. Bitwise operations additionally require a raw result;
both operand and result removals invalidate that exemption. Native and LLVM
integer `not` lower directly to a zero comparison. Opaque calls, object
identity, owned capture and storage demand boxed values. Unqualified arithmetic
and shifts remain conservative where target lowering contracts differ; the
existing WASM inline-range and shift-count proofs are unchanged. This follows
the distinction between semantic values and explicit input/output representation
requirements in [V8 Maglev](https://v8.dev/blog/maglev#representation-selection).

Functions without a full-width binding publication take one scan and allocate
no additional alias/CFG indexes. Otherwise the demand worklist is linear in
values and use/phi edges after canonical alias and reachability analysis: each
raw value is removed once and each conditional use is invalidated once. This
compile-time work buys correct persistent identity; raw-only checked arithmetic
and bitwise consumers retain zero-allocation homes. Final-linked native/LLVM
provider tests check identity, allocation failure and allocation-free numeric
paths; generic WASM exercises a mixed owner/view join and terminal cleanup.

A plain store can allocate when its result needs a boxed view of a raw
integer. The frontend authors a `CheckException` immediately after that store,
before a later effect or `TRY_END`; the existing preserved-Copy effect floor
keeps the check through optimization, SSA owns its handler payload, and
DropInsertion owns exceptional cleanup. The home keeps the published binding
on either continuation; its borrowed view never acquires a separate drop.
Cell and private-cell stores transfer existing cell objects without allocating.
PEP 709 restoration likewise transfers the already-boxed owned result of
`frame_home_take`, so its suppressed cleanup preserves the pending exception.

The compiler carries custody unchanged from the frontend to every entry:
- **Wire.** `FunctionIR.parameter_custody` and `OpIR.argument_custody` are typed
  fields of the versioned function contract, so they reach every cache digest.
  All-borrowed custody is the absent field. Generated `[[source_call_kind]]`
  rows (`op_kinds.toml`, projected as `kind_is_source_call`) name the source
  call spellings and their callable operand: a source call adopts every
  operand except a builder call's callable. Admission checks a builder call's callable
  custody against its builder's call form, requires a raw direct call to carry
  exactly its target's parameter custody, and rejects adoption by a runtime
  entry.
- **Declarations and linkage.** An extern declaration keeps its definition's
  custody, and the native linkage row freezes it for consumer objects.
- **Megafunction splitting** runs before RC placement and refuses a body whose
  RC is placed. The stub is the callable entry and keeps its custody; chunks
  and the stub's calls to them borrow. The stub moves each transferred argument
  into the split frame, and each chunk takes the bindings it reads out of the
  frame and hands back the live ones. So one owner holds each binding at a
  time, and a rebind or `del` inside a chunk releases it at the store.
- **Method loads.** `call_loaded_method` adopts the `(callable, self_or_null)`
  pair of its `load_method`/`load_super_method` with its arguments, as
  CPython's method-form `LOAD_ATTR` and `CALL` do (HF-216). Drop insertion
  moves each dead owner into the call; releasing the null sentinel is a no-op.
- **Targets.** The drop plane is custody's one consumer, and it runs exactly
  where the target plan claims deterministic Python lifetimes (the generated
  `DETERMINISTIC_LIFETIME` capability). A target without that claim, GC-managed
  Luau or a source target, has no reference for custody to move.

Callable code-slot publication is the metadata admission boundary. The shared
frontend emitter initializes signature, free-variable, cell-variable and
execution metadata before publishing any slot; runtime frame-plan caching may
therefore observe only a complete callable description.

Generator and coroutine terminal state has one runtime owner. Generated bodies
return or suspend without publishing a closed flag. Generator iterator dispatch
delegates to the same send primitive. Runtime completion publishes closure and
retires binding storage together, before caller-visible completion; close, throw
and repeated terminal operations consume that transition once. Construction
still initializes an open state. This preserves local finalizer order and
retained-frame observations across the complete callable family.

The executing side owns the rest of the contract:
- **Callee custody.** The invocation authority moves adopted arguments into a
  `Transferred` entry, and retains any argument it supplies from its own
  storage, such as a bound method's `__self__`. For a borrowing callee it keeps
  adopted arguments across the call and releases them when the callee returns.
  A compiled direct leg (a guarded call's resolved target, a `call_func` probe)
  compares the instruction's custody with the entry's declared custody at each
  position and releases what the instruction adopted but the entry borrows.
- **Adopted callables.** The invocation releases an adopted bound method before
  the callee runs, after taking references to its `__func__` and `__self__`; it
  releases any other adopted callable once the callee returns. A failure on the
  way still releases it exactly once.
- **Failure before the callee runs** (frame admission, binding mismatch,
  descriptor resolution, a pending exception): each adopted reference is
  released exactly once.
- **Guarded calls.** The resolved and fallback legs adopt identically.
- **Raw-carrier parameters.** An entry may convert a `Transferred` parameter to
  a raw carrier only where the representation plan proves its identity and frame
  visibility unobservable.
- **Frame records.** A runtime frame record that can outlive its activation
  holds its own references to the bindings it captures.
- **Frame exit order.** An exit captures its return value, publishes the frame
  bindings while its activation is still the active frame, and deactivates it
  (`trace_exit`), whose runtime then releases or moves the homes. A finalizer
  those releases run sees the caller as the active frame, as in CPython. No
  compiled code releases a home binding; the releases DropInsertion places
  before a `Return` (compiler temporaries with explicit boundaries) sit
  immediately before the terminator, after deactivation.

### 1.7 A removed frame's exit (HF-1204)

A rewrite that removes a generator frame still owes that frame's clear at
each of its exits. The only such rewrite is TIR generator fusion
(`spliced_frames.md`); the Python front no longer removes a frame (HF-1234:
`any()`, `all()` and `sum()` step the real generator). An unfused generator
clears through the runtime's frame clear. A fused one must release its
promoted slots in the order below at every exit; `frame_teardown_reverse_order.py`
and `genexpr_exception_exit_teardown.py` check both forms.

The rule. At an exit the clear takes three lists: the frame's slots in
slot order (`.0`, then the target bindings), the references on its
evaluation stack at that exit, and the references the exit pops before the
frame clears. CPython drops the popped references, then clears the stack
and the slots in the target's direction: top down and last slot to first
where the version table's `frame_clear_descending` row holds (3.14 on),
first slot to last before it. One object can sit in several places; each
Molt value is one reference, so its custody ends at its last place in that
sequence, and each object dies at its last reference. The target slot is
loop-carried: binding a new item ends the previous item's custody after
the store, as STORE_FAST does.

What the slots and the stack hold is also a target fact. `.0` is the
iterator through 3.14 and the original iterable from 3.15 (the version
table's `genexpr_keeps_outer_iterable` row; the frame then carries the
prepared iterator on its stack). A short-circuit exit leaves the loop's
iterator on the stack; an exhausted loop pops it. A tuple or list iterator
also drops its sequence when exhausted, on every target; a user iterator
need not.

These facts explain every measured row; no row is per exit kind. CPython
3.13.18, 3.14.10 and 3.15.2 (`-I -S -B`), objects `a` and `b` in a tuple:

| Exit | 3.13 | 3.14 | 3.15 | Why |
| --- | --- | --- | --- | --- |
| short-circuit on `b` | b, a | b, a | b, a | the stack and `.0` both hold the iterator, so `x` clears before its last reference in either direction |
| exhausted, tuple | a, b | a, b | b, a | through 3.14 the exhausted tuple iterator already dropped the tuple, so `x` holds `b` alone; on 3.15 `.0` still holds the tuple and clears after `x` |
| exhausted, keeping iterator | a, b | b, a | b, a | the iterator keeps the list alive until `.0` clears; the direction decides (held-out check) |
| short-circuit, keeping iterator, on `b` of a, b, c | c, b, a | c, b, a | c, b, a | as the first row |

The 3.14-to-3.15 difference on an exhausted tuple therefore needs no row
of its own: it is the `.0` row. `tests/differential/basic/frame_teardown_reverse_order.py`
holds each row as a section.

Measured exits (target 3.15, native, LLVM and WASM; the census sections
in parentheses). Short-circuit and exhausted exits of `any()`, `all()` and
`sum()` match (`any-short`, `all-short`, `any-exhausted`, `all-exhausted`,
`sum-exhausted`, the keeping-iterator rows). An exception out of the
predicate under `sum()` matches (`sum-raise`). A generator function's frame
consumed by a `for` loop in a function matches early and exhausted
(`fused-early-exit`, `fused-exhausted`); `generator_fusion` refused that
poll in every cell ("the consumer's IterNextUnboxed use of the iterator
has no accepting role"), so the real frame ran and no measured program
reaches a fused exit. A counted `range` sum has no observable frame (its
items are ints and the range has no finalizer).

On targets 3.13 and 3.14 the short-circuit rows print a, b although the
front's former builder released the item before the iterator (HF-1206).

#### A removed frame's exception exit

CPython attaches a raising frame to the traceback. Its slots clear when the
handler drops the exception, after the handler body. A rewrite that removes
the frame has no traceback entry to hold them: drop insertion ends the
frame's values on the exception edge, before the handler runs
(`genexpr_exception_exit_teardown.py`: Molt printed `a`, `caught`, `b`;
CPython prints `caught`, then the clear).

The rule, for every rewrite that removes or elides a frame: either the
raised exception owns the removed frame's references until it is dropped,
or the rewrite is refused unless an exception cannot leave the region, or
no reference the frame holds at a raising point can run Python code when
released.

Molt takes the first branch, in one place: TIR splices with frame states
(`spliced_frames.md`, HF-893). On a cold exception edge the splice links a
frame record per spliced level and binds the level's locals; the capture
puts the records in the traceback, and a captured record takes its bindings
over. The traceback then owns them until the handler drops the exception, as
CPython's frame does, and the hot path pays nothing.

- No front rewrite removes a frame. The Python front lowers `any()`, `all()`
  and `sum()` over a generator expression as a consumer loop over the real
  generator (`_emit_reducer_loop`); generator fusion splices the generator
  into that loop with its frame states (HF-1234). `sum()` over a list
  comprehension builds the list first, as CPython does. An earlier front
  inline removed the generator frame with no frame state: it released the
  frame's values on the exception edge, before the handler, and dropped the
  `<genexpr>` traceback entry (HF-1204).
- The TIR inliner's observable splice refuses a callee whose frame state is
  live at a callback point, and a raise is one (target 3.15 and 3.13,
  native, all match CPython, 0 sites inlined): locals made in the callee,
  refused at `CallClassCandidate` (molt-linux `20261215T092349Z-f606f480`);
  locals popped from a list argument, refused at `LoadMethod`
  (`20261215T093635Z-55298963`); locals that are only parameters, refused at
  `ExceptionPrepareRaise`, the raise itself (`20261215T094243Z-a940a8ee`).

---

## 2. The Insertion Algorithm

### 2.1 Insertion Point Choice

Drop insertion runs **post-optimization, pre-lowering**, in the separate terminal
`build_drop_pipeline`, not the optimization pipeline. `tir/pass_manager.rs` owns
the executable pass order. This position guarantees:

1. SSA is stable (no further CFG or ops mutations).
2. Representation facts (`repr_by_value`) are computed (the `ValueRange`/`Repr` analyses ran during optimization).
3. Liveness analysis over the final SSA is sound.
4. The result (IncRef/DecRef ops) round-trips through `lower_to_simple` (tir/lower_to_simple.rs:1898-1907 already maps `OpCode::IncRef`/`DecRef` to `"inc_ref"`/`"dec_ref"` SimpleIR kinds).
5. The terminal pipeline runs `refcount_elim` after insertion, preserving final
   destruction while canceling proved neutral retain/release pairs. It also runs
   during optimization; neither invocation uses nonescape as release permission.

Insertion point (b) is confirmed as the right choice. Options (a) (frontend pre-optimization) and (c) (per-backend) are rejected: (a) requires all optimization passes to maintain RC invariants under transformations — a large unsound surface, (c) triplicates logic and is the root cause of the current state.

### 2.2 Analysis Dependencies

The `DropInsertion` pass consumes:
- `ImmediateDoms` and `PredMap` (from `AnalysisManager`, tir/analysis/mod.rs) — for dominator-aware liveness backpropagation.
- `LoopForest` — to identify back-edges and loop-exit edges where loop-carried phis must be dropped.
- `AliasAnalysis` — for RC barriers, exact aliases, and conservative capture
  obligations. Escape state never establishes stack-only lifetime.
- `ValueRange` / `Repr` information threaded from `representation_plan.rs` — to filter out raw scalar values (`Repr::RawI64Safe`, `Repr::Bool`, `Repr::FloatUnboxed`) that carry no heap reference.

The pass is `Mutates::Cfg`: mixed-ownership joins may require critical-edge
splitting. The pass manager invalidates CFG analyses before later consumers.

**Critical note**: `IncRef`/`DecRef` opcodes are already listed as `opcode_is_side_effecting` in `effects.rs:171-172`. The `OpsOnly` constraint in `pass_manager.rs:66-68` explicitly states that `OpsOnly` passes must NOT add/remove ops that carry exception edges. `DecRef`/`IncRef` do not carry exception edges (they are not `CheckException`/`TryStart`/`TryEnd`/`StateBlock*`), so inserting them is sound under `OpsOnly`. However, because they are side-effecting, DCE will not remove them after insertion; this is correct.

### 2.3 Liveness Computation

Compute per-value liveness over the final SSA using a standard backward dataflow. The algorithm:

```
LiveOut[B] = ⋃ { LiveIn[S] | S is a successor of B }
LiveIn[B] = (LiveOut[B] \ Kill[B]) ∪ Use[B]
```

where:
- `Use[B]` = set of values used by ops in B before any definition in B (including block args).
- `Kill[B]` = set of values defined by ops in B (results of non-phi ops).
- Terminator branch args contribute to `Use` of the current block.
- Block args of successors that receive a value from this block's terminator contribute to `Use`.

Representation filter: when computing `Use` and `LiveOut`, exclude any value whose `Repr` is `RawI64Safe`, `Bool`, or `FloatUnboxed`. Raw scalar values carry no heap reference; inserting DecRef for them would be a type error and generate invalid code.

For blocks with multiple successors, a value is live-out if it is live-in in any successor. This is standard and over-approximates; the elim pass will remove any provably-redundant drops.

### 2.4 Drop Placement — Straight-Line Code

For each basic block B, work forward through its ops. Track the set of currently-live owned values at each program point. After the last op that uses a value V (V is in `Use[B]` but not used after position I), insert `DecRef(V)` immediately after op I if:
- V is not live-out of B (would be redundant if dropped at a successor).
- V's repr is not a raw scalar.
- V is not a block argument that flows to a successor (handled at the edge).
- V has an owned heap/boxed result contract; placement guesses never discharge it.

A value is "last-used at op I" when it appears in I's operands and does not appear in any op's operands at positions I+1...N, and does not appear in the terminator's branch arguments.

### 2.5 Edge-Carried Ownership and Phi Joins

When control-flow joins (block B has multiple predecessors), a value that is live-in to B may arrive from different predecessors with different live/dead status. The rule is:

- If V is live-in to B (i.e., live in B's argument set or used early in B), then each predecessor that does NOT use V after its last op and does NOT pass V as a branch argument to B must insert `DecRef(V)` on the edge (i.e., at the end of that predecessor block, before the terminator).
- If V IS passed as a branch argument, the ownership is "transferred" through the SSA phi: no drop needed on that edge.

This ensures each path drops V exactly once. The CondBranch case:

```
bb1: x = molt_add(a, b)     // x is Owned
     CondBranch(cond, bb2[x], bb3)   // x transferred to bb2 but NOT bb3
     // → Insert DecRef(x) on the edge to bb3
```

In TIR's MLIR-style block-argument encoding, "insert on the edge to bb3" means inserting `DecRef(x)` at the end of bb1 on the bb3 path. Because TIR has no explicit edge blocks (the CondBranch is the last op in bb1), the insertion must be done by splitting the edge: insert a new intermediate block `bb1_exit_bb3` containing `DecRef(x)` and retargeting the CondBranch's else-branch to `bb1_exit_bb3` which unconditionally branches to bb3. Edge-block splitting is a CFG mutation (`Mutates::Cfg`) and must be done before the final `OpsOnly`-only phase; alternatively, if both then and else arms of the CondBranch drop the same set, the drops can be inserted just before the terminator in bb1 (common-prefix hoisting — the refcount_elim loop-invariant pass handles this).

**Implementation choice**: to keep the initial pass simpler, emit drops at the *beginning* of successor blocks for values that die on entry rather than splitting edges. This keeps the pass `OpsOnly` (no block creation). The elim pass then handles the common case where both successors drop the same value by hoisting the drop to the predecessor. The edge-split form (cleaner, avoids redundant drops on hot paths) is the Phase 3 upgrade.

**Custody over every control arc.** One record in
`drop_insertion/availability.rs` (`PhiTransport`) owns what every canonical
control arc does with ownership. A terminator arc binds its target's block
arguments at its source's exit. A `CheckException` binds its operands to its
handler's arguments when it raises, and the normal continuation keeps every
owner. A `TryStart` registers its region: its arc keeps the handler reachable
for dominance, liveness and verification, and custody counts it among the
handler's entries, but no backend transfers through it and it binds nothing
(`dominators::exception_edge_binds_handler_arguments`). Each binding of an
owned argument is classified once:

- **transfer**: a function-owned root that the target body does not read moves
  its `+1` into the first argument it binds;
- **retain**: any other owned binding (a borrowed value, a root the target body
  still reads, or a root bound a second time) gets its own `+1` on that arc;
- **unowned**: a raw carrier, a non-owned argument, or a conditional result
  that the arc does not initialize.

A root's name gives up its object at a transfer, at an explicit release
(`CustodyEnd`, `DeleteVar`, a pre-existing `DecRef`) and at an operation that
adopts its own `+1` (§1.6).
From that point it owns nothing on any path until its definition runs again,
although that definition still reaches. Every placement asks one query,
`PointAvailability`: defined, initialized and still owned. A join or handler
entry therefore never releases a root that an incoming arc moved into its
argument, nor one that an earlier arc moved on some path into it. The block
argument releases the object at its own last use, on entry when nothing reads
it, or at its lexical boundary. Regression pins:

- `typing._load_collections_abc`: a list-comprehension result bound to
  `missing` moved into a block argument. Its source root was released on the
  `if not missing` return path, and the `missing` argument released the same
  object (`invalid object header before dec_ref` at `typing.py:605`).
- The public native `args_kwargs_eval_order` module: a loop tuple moved into the
  handler argument of every observation in a protected body, and the handler
  entry released the loop's own name as well.

Both are pinned by `ownership_memory/drop_insertion/phi_transport.rs` and
`store_var_transfer_phi_live_in_descendant_blocks_old_root_drop`.

**Lexical custody.** Python lifetime sources stay separate from transport. A
`store_var` local with positive `bound_local` provenance, a transferred
parameter and an explicitly released root are lexical: they keep their objects
to a Python boundary rather than their last SSA use. The one `bound_local`
producer is a comprehension's hidden local in code without frame homes (module
code, a class body). The SSA lift gives that store CPython's `STORE_FAST` rule:
it emits a `CustodyEnd` of the binding it replaces, right after the store, and
the scope's exit stores `missing`, which releases the last element. The scope's
entry store replaces nothing, as `LOAD_FAST_AND_CLEAR` starts from an empty
slot, so an element abandoned by an exception dies at that exception's landing
(HF-1055). The
obligation follows the object. A block argument that some arc moves a lexical
root into holds that object now, so it is lexical too. SSA placement (last use,
dead results, dead arguments, edge dying) never releases a lexical root. The
lexical planner releases it:

- before a Return that it reaches owned on every entry, unless the Return
  transfers it; and
- on a split of a terminator arc into a join that it does not reach owned the
  same way: another entry lacks it, or the arc re-enters the root's own
  definition without binding its argument to itself.

A move, an explicit release or an adoption ends custody by itself, and a
check's landing releases what its handler abandons. The return boundary, the
explicit `del` and rebind boundaries and loop rebinding all read this one
authority.

**Custody ends.** A front states where Python's reference ends and never
places a release. It emits a custody end (`CustodyEnd`) at each producer in the
inventory below. Drop
insertion is the one consumer: it turns each into a `DecRef` when the root is
pass-owned and deletes it otherwise. The reason is HF-492: a loop iterator must
live until the loop exits even when the body always breaks, so its release
point is lexical, not its last use, and only drop insertion may place it.
Four checks hold the rule at its edges. `lower_from_simple` refuses a `DecRef`
in a body that is not drop-complete. The verifier refuses a custody end in a
drop-complete body, and code generation runs that check at entry. A body's
placement is a typed state (`ReleasePlacement`, `Unplaced` or `Placed`): it
enters TIR `Placed` only when its wire states `drop_inserted`, and the terminal
drop phase admits only an `Unplaced` body, in every build, and leaves it
`Placed`. Before drop
insertion, a custody end is not a reader (`TirOp::is_custody_end`, generated
from `custody_end_opcodes`): a value that only its custody ends name is
unobserved, and a pass that retires the value retires them with it.

The custody-end producers are this inventory, and no other list counts them.
Each producer has a differential under `tests/differential/` whose output
changes if its release moves.

| Producer | Python boundary | Witness |
| --- | --- | --- |
| Python front `loop_lowering.py` | loop iterator at exit (`END_FOR`) | `basic/for_loop_iterator_custody.py` |
| Python front `local_bindings.py` | parameter moved into its cell (`MAKE_CELL`) | `basic/parameter_cell_custody.py` |
| Python front `statement_assignments.py` | `del` of a module global | `basic/deep_release_finalizers.py` |
| Python front `statement_assignments.py` | `del` of a nonlocal | `basic/nonlocal_delete_custody.py` |
| Python front `statement_assignments.py` | `del` of a local without a plain home | `basic/frame_binding_lifetime.py` |
| Python front `async_gen.py` (`_emit_await_value`) | awaiter after its await | `basic/await_completion_result_lifetime.py` |
| Python front `call_reductions.py` | saved cell after inline any()/all() | `basic/inline_reduction_saved_cell_custody.py` |
| Rust front `source_bodies.rs` | loop iterator at exit (`END_FOR`) | `basic/for_loop_iterator_custody.py` |
| Rust front `protected.rs` | pending return value at its region's end | `basic/generator_finally_return_lifetime.py` |
| Rust front `protected.rs` | loop iterator at a `break` or `return` | `basic/for_loop_iterator_custody.py` |
| Rust front `protected.rs` | return value when the final suite raises | `basic/generator_finally_return_lifetime.py` |
| Rust front `module_initializer/suspension.rs` | awaiter after its await | `basic/await_completion_result_lifetime.py` |
| `ssa.rs` | prior binding at a `STORE_FAST` rebinding | `basic/frame_binding_lifetime.py` |
| inliner `activation.rs` | inlined callee's bindings at its exit | `basic/frame_elision_finalizers.py` (fires: 2 call sites inlined) |
| inliner `activation_frame.rs` | value the splice holds for the activation | unwitnessed: no diagnostic shows it |
| inliner `splice.rs` | held callable at the activation's exit | unwitnessed: the splice refuses the witness |
| `megafunction_split.rs` | transferred argument in the split stub | unwitnessed: the pass keeps the witness whole |

A pass producer's witness exercises it only when the pass fires on that
program. `MOLT_INLINE_STATS=1` and the split pass's own line show what fired.
Each run was a Cranelift and an LLVM build on molt-linux:

- `frame_elision_finalizers.py` (`a74fbdc482`): `[E1] ... 2 call sites
  inlined into 2 functions`, so `activation.rs` fires. The same run reports `observable
  splice refused: a frame state stays on a callback point` for
  `ordered_locals`. No diagnostic names `activation_frame.rs` or a splice that
  completed, so those two rows have no witness.
- `megafunction_split_parameter_custody.py`: `kept
  py.megafunction_split_parameter_custody.long_body ... whole: InteriorReturn`,
  with a value return (10239 ops, `78f960ff03`) and with none (10245 ops,
  `a74fbdc482`). The Rust front
  declares every function `ExecutionContextPolicy::Local`
  (`module_initializer/declaration.rs`), and a local-context body keeps the
  single-exit rule (`megafunction_split.rs`), so the split never forms the stub
  custody end for a declared function's body.

Regression pins:

- `collections.namedtuple`: `_field_getter` looked dead at a loop exit through
  a `copy_var` alias, while scope cleanup still owned it until `return cls`
  (`collections/__init__.py:479`). Lexical roots are never edge-dropped.
- tinygrad's `or_clause`: a rebind closes the prior epoch only on its own path.
  The cleanup releases the current carrier, and the stale initial source is not
  released after it (`store_var_rebind_epoch_closes_old_scope_cleanup_candidate`).
- tinygrad's parsed `args` namespace: a source that moved into a live carrier is
  not released again at the return
  (`store_var_origin_carrier_live_to_return_cleanup_suppresses_source_release`).
- A local moved into a join argument on one arm only is released on the other
  arm's own arc (`store_var_boundary_moved_on_one_arm_is_released_on_the_other`).

Transport does not give a named local CPython's frame lifetime by itself. Where
lowering emits no scope-exit cleanup (module code, closures, boxed and async
locals), a local that reaches a shared exit without a common carrier is released
on its arc into that exit, before the exit's statements. That frame-retention
requirement remains a cross-layer contract (§2.6).

### 2.6 Exception Edges

C2 (commit `40bb0253b`) made exception observation universal: every
potentially-throwing op is followed by `CheckException(→ handler_label)`. The
exceptional edge leaves at the observation, not at the block terminator.
Liveness therefore enters handler demand at that operation
(`liveness/solver.rs`), and a value defined below a check is never live on its
exceptional edge.

Placement follows one availability rule, in `drop_insertion/availability.rs`.
An RC operation may name a root only where the root's definition reaches on
every path, exception edges included (`ProgramPointDominance`). A
conditionally-valid result must also lie inside the region its producer
initializes, which `OwnershipRootFacts` records: an `IterNextUnboxed` value is
initialized below its sole not-done entry. The completion test may follow the
step through empty, uniquely entered blocks, as the frontend's loops place it.
The iterator projections read the item in the same region; one walk,
`conditionally_valid_regions`, serves both (HF-1055). The root's name must also still own
its object (§2.5). Block dominance cannot answer this.
The full-CFG tree lets a definition below a check "dominate" its handler. The
terminator-only tree ignores the exception entries of a mixed block, such as
the exit that `raise; jump exit` shares with every check.

After ordinary placement, a check may leave the normal continuation still
needing an owned root that the handler path does not name, or its payload may
need a retained handler argument (§2.5). The exceptional cleanup planner in
`drop_insertion/exception_edges.rs` interns release suffixes by exact SSA root
and complete continuation. The terminal continuation includes the original
handler and its argument representations. A suffix reached by multiple
observations becomes a shared block that releases its captured root and
branches to its continuation. Every observation entering that suffix has
already proved the definition and initialization of every captured root through
`PointAvailability`; region registrations never enter it.

Handler arguments remain explicit block arguments. Retains run before releases
and preserve repeated-argument multiplicity. Unshared release prefixes remain
parameterized: alpha-equivalent prefixes share code by continuation, ordered
parameter representations, forwarded-argument count and retained positions.
Their incoming edges supply their own values. This preserves code sharing for
different SSA names without capturing another edge's values. Releases remain
in reverse creation order; labels use the whole function's exception namespace.

For a growing construction prefix, shared suffixes avoid emitting each
observation's complete release list and transporting it through block arguments.
Planning still visits each observation's release set; unrelated release
sequences need not share. This is a representation optimization, not a change
to Python lifetime, pending-error custody or supported behavior. Ownership-path
checks cover every failure position, repeated borrowed handler arguments,
point availability and pass idempotence. Public native and linked-WASM execution,
downstream lowering, emitted bytes and memory must establish product impact;
pass-level counts alone do not establish installed-user latency.

Native labels, check fallthroughs and operation snapshots retain actual emitted
Cranelift values for immutable definitions proven available by shared
`SimpleDefinitionFacts` and `SimpleExecutionDominance`. Availability alone does
not prove emission: a textually later initializer dominating a backward body
keeps explicit transport until its value has been emitted. Mutable definitions,
stack-backed storage, resume/frame custody and residual pre-SSA loop carriers
also retain their explicit transport.

Liveness and every native transport consumer use the existing `SimpleNameTable`
identity. Block boundaries retain compact bitsets; per-operation boundaries
retain sparse ID vectors, avoiding a full name-width bitset for every operation
in a sparse function. Variable, representation and storage projections are
resolved once after setup. Emitted values and unique definitions use that same
identity; no second interner or context registry is introduced. A transport plan
owns the deterministic order of its edge arguments, parameters and bindings.
Snapshots inspect an operation's defined IDs once, preserving unrelated values
across backend mini-CFGs without repeated string classification.

Structured lowering captures consumed phi definitions at their logical source
positions. A following load never implicitly writes a neighboring storage home:
join storage mutations are explicit IR definitions. This deletes the inferred
phi-home discovery/write lane without changing lexical lifetime or retain/drop
placement. Focused liveness and native codegen checks and current-source
public native/linked-WASM stdout replay pass against CPython 3.12 with Python
absent from guest PATH. Native guest stderr matches the oracle; independent
WASM guest-stderr attribution and the wider declared matrix remain open.

Production SSA definition verification now covers every executable exceptional block
through `ProgramPointDominance::compute_executable`. Each observation leaves
at its operation position, so definitions below an entering check are rejected,
as are captures available on only one arm. Handler-local definitions and
explicit block-argument payloads remain valid. Region registrations keep their
structural retention and label checks but do not manufacture execution paths.
The verifier's private terminator-only dominance metadata is deleted; this is
one shared dominator implementation with explicit analysis and execution views.
When exception-pop splitting creates a continuation with replacement arguments,
DropInsertion uses this same executable program-point authority to remap every
operation and terminator operand where those arguments are available. Protected
bodies entered only through an exception observation have no ordinary predecessor
path; a terminator-only remapper would leave stale pre-split argument uses.
Definition availability does not prove conditional initialization or ownership:
`PointAvailability`, `OwnershipRootFacts` and transfer custody still own those
obligations. Cleanup-run coalescing remains separate representation work;
component transport measurements do not qualify installed-user latency or the
full declared target/profile matrix.

`ExceptionRegions` carries pending-error custody through the landing into the
lexical handler. A `TryStart` only registers its region: it has no landing and
retains nothing, because no path enters its handler through it.

A lexical root may reach a join or exit whose other entries lack it. Its
release then sits on the normal arcs where its custody ends, and landings cover
the exceptional entries, because nothing downstream names the root any more.

Two residuals remain.
- Timing: such a release can precede a handler that CPython would run while the
  frame still holds the local.
- Order: landings release in reverse creation order. CPython unwinds expression
  temporaries that way, but clears frame locals in ascending order after the
  handler, while the traceback holds the frame.

Named-local lifetime on exceptional paths needs frame and traceback custody;
sorting alone does not model it.

### 2.7 Loop-Carried Ownership

A loop-carried phi value is a block argument of a loop header that is updated on the back-edge. Example:

```
entry: total = ConstInt(0)           // inline, no heap
loop_header(total):
  v1 = molt_add(total, step)         // v1 is Owned (new heap object when BigInt)
  DecRef(total)                       // total from previous iteration no longer needed
  loop (back-edge passes v1 as total)
loop_exit:
  DecRef(total_final)                 // loop exit value must be dropped
```

A header phi is an ordinary block argument; no loop-specific release rule
exists. Each arc into the header moves or retains a `+1` into it (§2.5). The
phi's last use releases it, like `DecRef(total)` above. A phi that nothing reads
is dead on entry to the header and is released there, once per entry, including
the value the loop exits with. A phi that only the exit reads dies on the arc
into the body and is released there by edge-dying placement. A lexical phi, a
Python local's carrier, is released on the back edge that rebinds it, after the
new value exists: CPython's `STORE_FAST` release on overwrite. A frontend rebind
that emits its own `CustodyEnd` releases it there instead. Pinned by
`dead_loop_phi_is_released_on_header_entry`, `loop_carried_phi_dropped_on_backedge`
and `store_var_boundary_transferred_through_loop_phi_releases_phi_once`.

The SimpleIR codegen path's own `loop_reassign_old_val` release
(`function_compiler.rs`) is guarded off for `drop_inserted` functions, so the
TIR pass stays the single RC authority (§4.1).

### 2.8 Representation-Aware Filtering

Before inserting any `DecRef(V)`:

1. Consume liveness's `raw_scalars`, projected from the shared `representation_facts::non_heap_values_for` authority. It uses the same value-keyed representation and exact scalar provenance as lowering; semantic annotations cannot suppress heap ownership.
2. If `Repr::RawI64Safe` or `Repr::RawI64FullDeopt` → skip (bare i64 register, no heap ref).
3. If `Repr::Bool` → skip (inline bool tag, no heap ref).
4. If `Repr::FloatUnboxed` → skip (bare f64 register, no heap ref).
5. If `Repr::MaybeBigInt` or `Repr::DynBox` → insert the DecRef. The runtime's `molt_dec_ref_obj` in `runtime/molt-runtime/src/object/ops.rs` fast-paths non-pointer tags. Cranelift's corresponding emission authority is `runtime/molt-backend-native/src/native_backend/simple_backend/refcount.rs`. These tagged-value guards do not authorize passing arbitrary raw integer bits to the runtime.
6. Producer-proven None → no insert needed. `Repr::Never` is only the carrier lattice's join bottom, never defined-value non-heap evidence: `Repr::default_for(TirType::Never)` floors to `DynBox`. Bool/F64 annotations likewise stay boxed, and float subclasses retain their heap obligation.

This filtering ensures that the `checked_int_loops` fast loop's raw-i64 accumulators receive zero RC ops — the performance contract is preserved structurally.

### Boxed field ownership boundary

Register RC and field RC are distinct projections of the same representation
authority. `non_heap_values_for` admits checked full-i64 carriers for local
drop elision; `non_heap_boxed_values_for` excludes those carriers because
overflow-safe boxing may allocate BigInt. DSE and SROA consume the latter.
Only exact None/bool/float and inline-safe integer facts discharge field ownership.

Field initialization retains incoming heap values. `object/field_storage.rs`
owns the backing transition: ordinary inferred fields live inline until dictionary
materialization, then exclusively in that dictionary. Build the complete dictionary,
publish it, clear all transferred words, and only then release retired owners.
Allocation failure preserves the original state. Repeated materialization is a
read, not a merge; dictionary replacement/reset never resurrects old inline values.
Genuine declared slots remain independent, including same-name dictionary keys.
Their provenance belongs to sealed class layout, not mutable Python `__slots__`.
The sealed type also owns the exact frozen field-offset map; namespace mutation
cannot redirect physical traversal, and GC/materialization never probe mutable
namespace keys. Heap and stack constructors initialize physical fields to the
existing immortal missing singleton. Zero bits remain the valid float `+0.0`;
signed zeros survive exposure, deletion, reset, and slot-state serialization.

Class attachment compares the sealed physical type, shape, extent, exception
layout, dictionary/weakref permissions, and named field offsets before replacing
the owned class edge. Compatible reassignment preserves values; incompatible
reassignment fails without mutation. Public attribute mutation uses this same
authority after custom setters and data descriptors. Tuple-subclass construction
has one fresh unpublished tuple initializer: retain elements, attach the owned
class, then publish. Its layout is admitted before evaluating user iterables.
The exact empty-tuple singleton is never reclassified. Specialized dataclass
storage has no proved reassignment layout mapping yet: published reassignment
fails explicitly rather than invoking its unpublished construction primitive.
That cell is not a CPython compatibility claim.

Physical class sealing does not freeze Python behavior. The unsafe runtime API
uses caller storage only when its entire MRO is immutable and nonfinalizing;
mutable classes use the same owned heap constructor even if no `__del__` exists
yet. Published class replacement preserves this lifetime requirement for scoped
objects as well as physical layout compatibility. Checking only at construction
for a currently absent finalizer cannot protect against later class mutation and
receiver resurrection. The caller must separately prove every owner dies before
the backing storage. No compiler producer/verifier establishes that lifetime, so
the old class-frame opcode and its backend-specific realizations are retired.

Dataclasses use ordinary instance storage and class dispatch. Their generated
initializers own field assignment as ordinary methods; allocation, failed
initialization, finalization, slots and dictionary exposure use the same
authorities as handwritten classes. The former dataclass heap kind, descriptor
vectors, constructor pair and class-attachment ABI have no producer and are
retired together. No per-instance dataclass metadata partition or projection
competes with the real class layout. Class reassignment uses that layout's
existing compatibility and edge-publication transaction.

The boxed and pointer get/set/init ABIs delegate to `object/accessors.rs`.
Generic lookup, deletion, GC, and serialization project the same storage owner.
Internal missing words and absent metadata pointers are not Python referents;
actual stored `0.0` is. The generated `BoxedFields` shape owns every classless
compiler-allocation word, including its tail. Named class fields, boxed captures,
and task payloads have distinct structural admission and one traversal/detachment
authority each; a raw flag is not permission to scan arbitrary byte allocations.
Publication precedes displaced-owner release; dictionary backing stays pinned
across callbacks. A dictionary miss is not retried, and callback exceptions are
not swallowed. Typed public loads retain normal missing-attribute/class fallback.

`tir/passes/typed_slot_access` owns field-access history along single-predecessor
unconditional normal chains. Joins, backedges and implicit exception edges do not
inherit predecessor end state. It proves inline backing, boxed-neutral old words,
and present loaded values independently. Raw boxed allocations start with neutral
zero words; class fields start missing. A stored unknown value may itself be the
internal missing marker: presence requires exact producer or allocation evidence.
Proven reads retain presence knowledge for later reads but revoke pristine writes.
MemorySSA retains this plan for MemGVN; module promotion uses its exact-site
regions for seed and loop legality. DSE consumes its removable-store sites; native lowering
projects its initialization/direct-store modes through unique matching source
origins onto the current, unoptimized instruction stream. Duplicate origins fail
closed. Capture, observation, or an undischargeable release permanently revokes
pristine history. SROA uses the same fixed-allocation/field-extent admission plus
whole-root unobservability and boxed-neutral writes throughout. The extent excludes
the universal trailing dictionary word for class instances; classless boxed
allocations own the full payload. Neither pass may erase final fields on a
finalizer-bearing root. Shape-valid plain loads or stores alone prove neither
callback freedom nor ownership neutrality. Context-free field accesses remain
GenericHeap; only this exact-site plan may refine them to physical Field regions.

#### Field-read census (2026-12-10)

A source census measured how much of real code this plan can reach. It read
75,984 field reads in 2,376 files and 41,179 functions: the pinned CPython 3.15.2
Lib, the program corpus, Django 6.1.2, SQLGlot 30.24.0, Jinja2 3.1.6 and
tinygrad.

- 1.4% of field reads (1,039) are on objects allocated in the same function.
  This is a source estimate of the reach of `typed_slot_access`.
- When a load may invoke a fallback, MemorySSA treats it as a Def.
  Two consecutive `self.x` reads can therefore fail to merge.
- 70.9% of reads sit after a join, in a loop or in a handler.
- 28.6% of reads repeat an available read of the same receiver and field when
  calls are ignored. The share is 11.7% when any call kills. Two thirds of these
  need forwarding across a join.
- 55.5% of `self.x` reads (23,441 of 42,264) name a field that `__init__`
  always sets.
- 83.3% of the 8,294 fields a constructor writes are never written by another
  method of the class. 58.4% are written nowhere else in the corpus by name.
  These cover 43.8% and 29.2% of 40,028 `self.x` reads. This count covers five
  corpora (not the program corpus); 30 of 694 CPython Lib files use syntax the
  3.12 parser rejects and are excluded.

The census reads source with the standard `ast` module. It counts
static sites without execution weights. Receivers are classified by name (`self`, a local
bound to a class call, other). Classes and fields are matched by name within a
module, and writes by attribute name across a corpus. It has no TIR counts. The
TIR-level acceptance metric is the per-function count of field loads, loads
proven pure and loads MemorySSA classifies as Def, before and after.

Proving receiver facts would extend the reach of join refinement.

1. Class layout becomes a type fact on the SSA value
   ([78 — whole-program type flow](78_whole_program_type_flow.md)).
2. Field presence becomes a class-level always-defined fact over every
   allocation site of the class, with immutable-after-construction as a second
   class-level fact.
3. MemorySSA gets one memory location per (class, field), with write summaries
   for calls ([02 — MemorySSA](02_S5-memssa.md)).
4. GVN and LICM then forward and hoist field reads across joins and loops.
5. `typed_slot_access` shrinks to definite initialization inside constructors.

Native, LLVM, and WASM direct field paths consult the shared `HEADER_FLAG_HAS_PTRS`
ABI after admitting the receiver. Dictionary publication/reset and missing-sentinel
stores retain that sticky exclusion, including scalar-to-scalar stores and init
paths. Runtime accessors resolve the actual backing; no backend owns a mirror.
Fresh immortal missing words do not set HAS_PTRS or require release. An inline
read additionally admits the loaded value as an immediate, routing pointers
(including missing) to normal runtime resolution. Scalar initialization therefore
retains its direct path. The compiler has no admitted class-frame operation:
the former native-frame versus LLVM/WASM-heap split lacked an owner-lifetime
proof and is retired. Direct unsafe runtime callers use one initializer.
Caller-managed storage uses the same SCOPED flag as arenas, normal RC, and an
owned class edge. Terminal
destruction releases class and field owners, while storage reclamation/accounting
remains with the frame or arena. An immortal header is not a frame-lifetime proof.
Raw `Alloc` stays heap-owned; the incomplete raw `StackAlloc` contract is rejected
by shared target admission. Explicit arena boxed storage uses the same size-class
or exact-sidecar extent authority as heap storage and must release all owners
before reset/free. SROA deletes a complete unobserved boxed-neutral root, including
transparent aliases, stores, and RC, or preserves it in full. Its finalizer and
escape exclusions remain mandatory.
These are implementation contracts; source-bound target execution is required
before a conformance or release claim.

### 2.9 Suspension Point Survival

The shared activation normalization is in
`drop_insertion/activation.rs`:

1. `StateYield(value, next)` becomes `StateSet(next)` and `Return(value)`.
2. `StateTransition` saves the pending state, calls the canonical
   `molt_future_poll` ABI, and tests the exact pending sentinel with `IsPending`.
   The pending arm registers `TaskWait` and returns. The ready arm stores the
   result in its explicit closure slot when required, saves the running state,
   and follows the ordinary continuation.
3. DropInsertion places releases and result transfers on that explicit CFG.
   Resume entries can use only arguments, definitions dominated within this
   invocation, and explicit closure loads.
4. `StateDispatch` transports an explicit saved-state to control-label map.
   State identifiers need not equal labels, and multiple states may select one
   label. Native, LLVM, and WASM consume this shared transport; they do not infer
   targets from physical operation order or hidden suspension operations.

Runtime frame teardown releases stored references. An invocation release never
stands in for releasing a frame slot, or vice versa. The existing activation
and exception-region tests protect this distinction; public compiled guest
execution is still required to establish target conformance.

---

## 3. The Elision and Optimization Layer

Drop insertion produces a correct but potentially un-elided set of RC ops. The pipeline then applies optimizations in this order, using existing passes with targeted extensions:

### 3.1 refcount_elim (existing, tir/passes/refcount_elim.rs)

Already implements:
- Intra-block adjacent IncRef+DecRef pair elimination (Steps 2a/2b).
- Representation-proven non-heap RC removal; frame allocation candidates remain owned.
- Cross-block dominator-edge elimination (Step 3).
- Loop-invariant IncRef+DecRef elimination (Step 4).
- Deferred-RC: values with no heap exposure have all their RC ops removed (Step 5).
- Unique-ownership DecRef→Free promotion (Step 6).

After drop insertion, `refcount_elim` runs again (a second invocation is added to the post-insertion pass sequence). The new insertion supplies the ops that the elim pass was previously starved of — now it can prove more elisions.

**Exception transfer barriers.** Post-drop balanced-pair cleanup may remove
`IncRef`/`DecRef` pairs only across ops that execute on the same control-flow
path. `Raise`, `CheckException`, and `TryStart` are RC barriers in
`AliasAnalysis::is_rc_barrier`: `Raise` does not fall through, a
`CheckException` carries an implicit handler edge, and a `TryStart` is an
impure region registration. DropInsertion retains a check's payload in the
check's landing block, on the exceptional path only (§2.6). A pair around the
check would not be a balanced same-path pair, because the handler edge skips
its trailing `DecRef`. A `TryStart` never transfers and binds no payload
(`dominators::exception_edge_binds_handler_arguments`), so DropInsertion
places no retain around it. `lower_to_simple` materializes handler
block-argument stores before emitting either op. A check's stores carry its
retained payload into native lowering; this protects
`functools.cached_property.__get__` native lowering from releasing the
descriptor owner while the handler path still needs `self`/`instance`. A
`TryStart`'s stores copy bits and carry no reference: every executed entry
into the handler is a check that stores its own payload first. Drop
insertion and exceptional landings read only the edges that bind; post-drop
refcount cleanup and SimpleIR lowering read every exception-transfer edge.
Pinned by
`exception_edge_borrowed_payload_retains_for_owned_handler_arg`,
`try_start_registration_retains_nothing_for_its_payload`,
`dead_handler_argument_unbound_at_region_entry_releases_what_its_check_moved`,
`post_drop_keeps_check_exception_edge_payload_retain_release`,
`post_drop_keeps_rc_pair_across_try_start_registration`,
`exception_control_transfer_ops_are_rc_barriers`,
`check_exception_materializes_handler_arg_stores`, and
`try_start_materializes_handler_arg_stores`.

### 3.2 Borrow Inference (new, part of DropInsertion)

Borrow admission is an explicit ownership contract, not an inference from a
callable name or a last-use position. If the caller already holds an owned
reference throughout a borrowing call, another temporary retain may be
unnecessary, but the caller's original owned reference still requires its final
release. A value borrowed from a container needs a live-owner proof across the
call; callbacks can mutate the container and destroy its last reference. Merely
observing `call(V); DecRef(V)` does not authorize removing that release.

### 3.3 Future Reuse/FBIP Integration

After drop insertion, a future end-to-end reuse implementation could pair proven-unique
`DecRef` operations with representation-compatible allocations. No annotation-only pass or
runtime-token ABI is retained: analysis, lowering, ownership/finalizer safety, and allocation-count
proof must land as one executable authority.

### 3.4 Expected Overhead on Hot Benchmarks

| Benchmark | Current | Post-drop-insertion | Notes |
|---|---|---|---|
| `bench_sum` (RawI64Safe) | Baseline | 0 overhead | Fast loop carries raw i64, Repr filter eliminates all drops |
| `bench_fib` (BigInt at large n) | Leaks | ~1 inlined tag-check/branch per iteration | `emit_dec_ref_obj` fast-path; Perceus fuses alloc/free |
| `bench_sieve` (list-int, no boxed int) | Baseline | 0 overhead | `FlatListInt` repr, no heap-alloc int temps |
| string concat loop | OOM | Bounded by 1 drop/iter | Must drop old string before alloc of new one |
| BigInt accumulator (n=1M) | 297 MB leak | O(1) RSS | Drop closes the loop on each iteration's temp |

---

## 4. Backend Lowering

### 4.1 Native / Cranelift

`OpCode::DecRef` already lowers in the SimpleIR path via `emit_dec_ref_obj` (`simple_backend.rs:1076`), which emits an inlined tag check + conditional `molt_dec_ref_obj` call. The TIR→SimpleIR round-trip maps `DecRef` to `"dec_ref"` (`lower_to_simple.rs:1903`), which the Cranelift backend handles at `function_compiler.rs:3630` in the `match op.kind.as_str()` handler.

No new native-backend code is needed for DecRef emission — the mechanism already exists. What changes is that the TIR pass now *populates* those ops; the backend transparently lowers them.

The existing loop-body reassignment dec-ref in `function_compiler.rs:3566-3628` must be **disabled** once the TIR drop pass is live for that function, to avoid double-drops. The disable condition: if the function's TIR was processed by the drop insertion pass (detectable by a function-level attr `"drop_inserted": true` set by the pass), skip the `loop_reassign_old_val` path in the SimpleIR backend. This is the Phase 4 cleanup task; it is not a structural blocker for Phase 1 correctness because the loop-reassign path only fires on a narrow subset and the TIR drop pass inserts the same DecRef, but it WILL cause double-free if both paths fire simultaneously. **Phase 1 must include this guard from the start.**

**Current invariant:** SimpleIR transports completed ownership as leading
`drop_inserted` and `exception_region_drops_inserted` facts. They describe the
original function's CFG; copying them cannot authorize owners introduced by an
outlining transform. Megafunction splitting therefore runs before terminal
ownership, and refuses already lowered bodies without mutating the function or
its symbol reservations. Native and WASM bound initial bodies before TIR and
partition optimization growth before the module phase. The shared cached
pipeline rebuilds SSA and analysis only for new stubs/chunks, preserving the
optimized TIR of unchanged functions. The generated transport allocations,
element reads, wrapper calls and exceptional exits then receive their own drop
plans. There is no post-RC splitter or separate native cleanup lane for newly
generated wrappers.

> **ACTIVATION FINDING (2026-06-05, RC activation session) — §4.1 understated the native RC overlap; it is an ACTIVATION PREREQUISITE, not a Phase-4 cleanup.** Two things were discovered when DropInsertion was wired into `build_default_pipeline`:
>
> 1. **The activation-blocker abort was a borrow-alias double-drop, NOT carrier resolution.** The lowered loop loads its carried accumulator via `load_var`→`Copy` every iteration; the per-SSA-value drop pass dropped EACH copy of the one live object → refcount underflow → premature free → `invalid object header before dec_ref` UAF at n≥50k. **Fixed**: liveness (`liveness.rs`) and drop placement (`drop_insertion.rs`) now operate in **alias-root space** (a `Copy`/`TypeGuard` borrow alias — §1.2 — shares its root's single ownership obligation; build the union-find via `alias_analysis::build_alias_union_find`). Each heap object is dropped exactly once. A `loop_slot_accumulator_no_double_drop` regression asserts the invariant. Also: the `drop_inserted` marker now round-trips losslessly through `lower_from_simple` (it re-sets the func attr after stripping the transport op — the native module-phase re-lift previously lost it), and DropInsertion is idempotent on a re-lifted function.
>
> 2. **The native backend runs its OWN value-tracking RC that NEGATES the TIR drops on loop-carried accumulators.** `function_compiler.rs` tracks heap results in `tracked_obj_vars` and releases them via `drain_cleanup_tracked_dedup` at exits (Swift-ARC: retain-at-store, release-at-scope-exit), with loop-var `last_use` extended to function-end. For `s = s + "x"` / `total = total + 1`, this tracking keeps the carried object alive so the TIR `DecRef(old)` only brings its refcount 2→1, never to 0 → the **headline leak case (loop accumulators) is NOT closed by activation alone** (measured: string-concat 0/n freed; bigint-accumulator only the 2 dead intermediates/iter freed; O(n) residual RSS). The two ad-hoc loop paths (`loop_reassign_old_val` dec-side, store_var `inc_ref(new)` inc-side) are now guarded by `!drop_inserted`, but the **broad value-tracking system is not** — and gating only those two is insufficient. **Activation prerequisite (Phase 5, expanded):** for `drop_inserted` functions (which never include exception-handler functions — the drop pass bails on those, so the marker is never set there), the entire native value-tracking RC must be suppressed so the TIR drops are the SOLE RC authority: skip heap-result registration into `tracked_*`, skip every `drain_cleanup_tracked_dedup` call (~18 sites at ret/label/check_exception/loop boundaries), and drop the func-end `last_use` extension. This is a multi-site change with real double-free risk and MUST be verified per-site against the corpus under `MOLT_ASSERT_NO_LEAK=1`. Until it lands, the passes stay dormant in `build_default_pipeline` (wiring them ships the O(n) residual leak).

> **ACTIVATION FINDING #2 (2026-06-05/06, Phase-5 native-RC retirement session) — the §4.1 native-RC retirement is DONE and verified; activation is blocked by a DIFFERENT, newly-surfaced drop-pass soundness gap. Passes remain DORMANT.**
>
> **(A) The Phase-5 native-RC retirement (finding #2 above) is COMPLETE and was verified GREEN while the passes were temporarily wired:** the native value-tracking RC is now suppressed for `drop_inserted` functions at its SINGLE source — heap-result *registration* into `tracked_*`/`block_tracked_*`/`entry_vars` is gated on `!drop_inserted` (that one gate makes every `drain_cleanup_tracked_dedup`/entry-drain/ret-cleanup site a no-op, since those lists stay empty) — PLUS four sibling gates the registration gate does NOT cover: the `slot_backed_join_slots` exit-teardown, BOTH func-end `last_use` extensions, the slot-backed join-slot **store** inc/dec (`emit_inc_ref_obj`+`dec_ref` around `stack_store`), the slot-backed join-slot **load** inc-on-read (two sites, `load_var`/`copy_var`), and the SimpleIR `compute_rc_coalesce_skips` (`rc_coalescing`) skip-set (returns empty under `drop_inserted` so the TIR `DecRef`s are not mis-paired and nulled). Search `design 20 §4.1` in `function_compiler.rs`. **Measured WHEN ACTIVE:** memory corpus 4/4 + 4 new per-site (`rc_sites_*`) + 2×30M leak repros all byte-identical, `MOLT_ASSERT_NO_LEAK=1` clean, within RSS caps — string-concat 0→**n** freed, bigint accumulator O(n)→**O(1)** RSS (1M-iter peak 8 MB), 30M-iter repros bounded at 8 MB; peel 9/9 native + 9/9 llvm with the raw lane carrying **zero** RC ops (0 % perf delta on a 30M-iter raw loop, 0.21 s vs 0.21 s); LLVM string/bigint/fib leak-closed too.
>
> **(B) Three drop-pass SOUNDNESS fixes landed (correct, unit-tested, behavior-neutral while dormant):**
> * `terminator_args_to_target` — a value passed as a branch ARG to a successor transfers ownership to that successor's block param and must NOT be edge-dropped at the successor's entry (the prior edge-dying rule double-freed it). Fixed a `while True: break` UAF. Test: `branch_arg_transfer_not_edge_dropped`.
> **Retired suspension bailout.** Lowered poll bodies now use the same terminal ownership pass as ordinary functions. Explicit activation exits and closure storage replace the former `has_state_machine()` bailout; see sections 1.3 and 2.9. `AllocTask` remains a construction/inlining fact, not an exemption from ownership.
> * `refcount_elim::run` now honors the `drop_inserted` marker (falls back to the balance-preserving subset, like `run_post_drop`). The native/LLVM module phase RE-RUNS the whole per-function pipeline on already-`drop_inserted` functions (post-inline rebuild / module-slot promotion); on that re-run the FULL `refcount_elim` Step 5/6 was DELETING the lone ownership-release DecRefs (re-opening the leak — this is why LLVM string-concat leaked even though the drop pass had inserted the DecRef). The marker check closes it. (A `loop_carried_phi_dropped_on_backedge` test pins the real-phi loop-accumulator drop shape.)
>
> **(C) HISTORICAL / SUPERSEDED — this 2026-06-06 activation blocker text is preserved as audit trail, not current status.** Later same-file findings corrected the module-store hypothesis, cache-confound analysis superseded the broad stdlib-module-init claim, and the 2026-06-18 Python lifetime authority invariant above is the current drop-insertion rule. A 40-sample random sweep of `tests/differential/basic` on native (passes WIRED) showed **13/40 NEW `invalid object header before dec_ref` UAFs**: `args_kwargs_eval_order`, `bool_short_circuit_order`, `comprehension_nested_lambda_scope`, `nonlocal_and_class_closure`, `class_mro_entries_with_bases`, `method_find_custom_class`, `import_package_init`, `context_return_unwind_scope`, `dict_subclass_slots_weakref_ref`, `recursion_limit`, `call_arity_trampoline`, `async_generator_athrow_after_stop`, `asyncgen_hooks_api`. Minimal repro: a **module-global** list + a function that reads it (`log = []`; `def side(t,v): log.append(t); return v`; `side("a",False) and side("b",True)`) → UAF. Root cause class: the drop pass treats values whose single owning reference is held by a longer-lived container (the **module dict** for a global binding; likely also cell/closure storage) as ordinary dead temps and drops them, freeing an object another function still reaches via the global/cell — the drop is on a path where the object is NOT actually dead. The drop pass's ownership-transfer set is INCOMPLETE: it covers Return values and branch args, but NOT global/cell stores. **NOTE:** this is NOT the §1.2 "ModuleSetAttr/ModuleCacheSet = borrowed, caller drops at last use" case as written — the UAF means either that convention is violated by the runtime/codegen (the global store does not actually inc-ref, so the function's drop is the last ref) or the module-dict binding IS the sole owner (so the function must transfer, not drop). RESOLVING THIS REQUIRES auditing the `molt_module_cache_set` / global-load refcount contract end-to-end (drop pass ⨯ runtime), not a localized drop-pass tweak. **Until the drop pass is sound across the full `tests/differential/basic` corpus (native AND llvm) under `MOLT_ASSERT_NO_LEAK=1` with ZERO new UAFs, the two passes stay OUT of `build_default_pipeline`.** Everything in (A)/(B) is already on `main` behind the `drop_inserted` marker (inert while dormant), so activation is a 2-line pipeline append + restoring the +2 pinned-pass-name entries and the `stats.len()` 28→30 assertion.

> **ACTIVATION FINDING #3 (2026-06-06, ownership-audit + arg-cleanup session) — Finding #2(C)'s root-cause hypothesis is CORRECTED by a full runtime audit; ONE more native-RC gap was found and FIXED (inert behind the marker); the remaining blocker is now NARROWED to a drop-induced native-codegen bug in the closure-CALL path. Passes remain DORMANT.**
>
> **(A) The §1.2 store/load ownership table is CORRECT — the runtime was audited end-to-end and matches.** Finding #2(C) speculated the global-store convention might be violated. It is NOT. Verified against the runtime source (file:line):
> | op | runtime fn | contract | evidence |
> |---|---|---|---|
> | global-binding store (`module.x = v`) → `ModuleSetAttr` | `molt_module_set_attr` → `dict_set_in_place` | **Borrowed (container inc-refs)** | `object/ops.rs:9246,9273` inc_ref the heap value; `builtins/modules.rs:5126` |
> | module-object cache (`sys.modules`) → `ModuleCacheSet` | `molt_module_cache_set` | **Borrowed (inc-refs)** | `builtins/modules.rs:4302` `inc_ref_bits(module_bits)` |
> | dict/list element store → `StoreIndex`/`StoreAttr` | `dict_set_in_place` | **Borrowed (inc-refs)** | `object/ops.rs:9246,9273` |
> | closure cell store → `ClosureStore` | `molt_closure_store` | **Borrowed (inc-refs)** | `builtins/functions.rs:5324` |
> | function closure store | `function_set_closure_bits` | **Borrowed (inc-refs)** | `object/layout.rs:841` |
> | global LOAD (`x` in a function) → `ModuleGetName`/`ModuleGetGlobal` | `molt_module_get_attr` / `molt_module_get_global` | **Owned (+1)** | `builtins/modules.rs:4832,4863` `inc_ref_bits(val)` before return |
> | closure cell LOAD → `ClosureLoad` | `molt_closure_load` | **Owned (+1)** | `builtins/functions.rs:5305` |
> | subscript → `Index` (list/tuple/dict element) | `molt_index` | **Owned (+1)** | `object/ops.rs:4019` (list), `:3563` (dict) |
> So the drop pass IS correct to drop the local ref after a borrow-store, and to drop a loaded-owned value at last use. The §1.2 table needs no change. The module-global minimal repro (`log = []` + `def side`) NO LONGER UAFs after (B); several of the original 13 (`bool_short_circuit_order`, `args_kwargs_eval_order`, `comprehension_nested_lambda_scope`, `import_package_init`, `class_mro_entries_with_bases`, `call_arity_trampoline`, `context_return_unwind_scope`) now PASS byte-identical with the passes wired.
>
> **(B) FIXED — the SECOND un-gated native value-tracking RC source: per-call-site dead-argument release (`arg_cleanup`).** Finding #2(A) claimed the heap-result *registration* gate (`function_compiler.rs:24441`, `!drop_inserted`) is the SINGLE source feeding every drain site. That is true for the `tracked_*`/`block_tracked_*` lists — but the `"call"` op handler ALSO computes a SEPARATE `arg_cleanup` set DIRECTLY from the SimpleIR `last_use` map (`function_compiler.rs` ~line 15414), NOT from the tracked lists, and `local_dec_ref_obj`s every call argument that dies at its call. With the TIR drop pass active this DOUBLE-FREES every dead call arg (the TIR pass already emits `DecRef(arg)` after the call) → the exact heap-layout-dependent `invalid object header before dec_ref` / refcount-underflow abort. **Fix (this session): gate the `arg_cleanup` population on `!drop_inserted`** so for drop-inserted functions the TIR `DecRef`s are the sole authority (empty `arg_cleanup` → emit-loop no-op, root-filtered retains become identity, `already_decrefed` un-polluted). Verified WHEN ACTIVE: `recursion_limit` (-6 abort → exit 0 byte-identical), `method_find_custom_class` (intermittent -6 → deterministic pass), and the whole call-arg-double-free class fixed. The OTHER call handlers were audited: `"call_internal"`/`"call_guarded"`/`"call_func"`/`"call_method"` have NO un-gated `arg_cleanup` (only the `tracked_*` drains, already gated). This is a complete sub-piece of the Phase-5 native-RC retirement: when shared DropInsertion marks a function with `drop_inserted`, this native call-argument lane is suppressed and the TIR `DecRef`s are the release authority.
>
> **(C) THE REMAINING BLOCKER — a DROP-INDUCED native-codegen value-confusion in the closure-CALL path.** After (B), the residual native-corpus failures are closure / `nonlocal` shapes (e.g. `nonlocal_and_class_closure`) that fail as `TypeError: 'function' object is not subscriptable` (exit 1, a caught Python error, NOT an abort). **Tight isolation (verified):** `def f(): x=1; def inner(): return x; return inner()` (READ-ONLY capture, CALLED) FAILS with drops active but PASSES byte-identical on the dormant `main` backend → a genuine drop-INDUCED regression, not pre-existing. `def f(): x=1; def inner(): nonlocal x; x=5; return x` (closure created but NOT called) PASSES. So the trigger is **closure-create + closure-CALL + drop insertion**, independent of `nonlocal`/cell-write and of whether `x` is returned (a variant returning a constant after the call STILL fails). **Runtime ground truth** (`MOLT_DEBUG_SUBSCRIPT=1` + `MOLT_DEBUG_DECREF_ZERO=1` on the active binary): the indexed object is a LIVE function (`type_id=221`, freed only AFTER the subscript) — so this is a VALUE confusion, NOT a use-after-free: the SSA value that should hold the closure env tuple/cell holds the inner FUNCTION object at the `Index` site. **Drop-pass trace** (alias-root + producer, for `nlb__nonlocal_basic`): every inserted DecRef is individually RC-balanced — `DecRef(cell=list_new)`, `DecRef(closure_tuple=tuple_new)`, `DecRef(function=func_new_closure)` each exactly once; `func_new_closure` classifies as `OwnedValue` (its result is its own alias root, correctly droppable). So the bug is NOT an RC imbalance in the drop pass; it is the inserted `DecRef`/`IncRef` ops perturbing the native backend's Cranelift variable/slot management for the closure-call's env-extraction (`call_guarded` reads `molt_function_closure_bits(func_obj)` at `function_compiler.rs:16289-16300`, prepends it as arg 0; `inner` then does `Index(closure, 0)`), such that `inner` receives the function object instead of its closure tuple. **NEXT (de-risked):** re-wire the two passes, build the read-only-capture-called repro, dump CLIF (`MOLT_DUMP_CLIF=1 MOLT_DUMP_CLIF_FUNC=...`) for `__inner` and the creating fn WITH drops vs the dormant CLIF, and find where the env-extraction operand or the function-object variable diverges — the fix is almost certainly a native `call_guarded`/closure-env slot-reuse guard that must respect the inserted RC ops (mirror the `!drop_inserted` slot-store/slot-load gates already in `function_compiler.rs`), NOT the (proven-balanced) drop pass.
>
> **WORKFLOW LESSONS (cost most of this session):** (1) the per-session backend daemon caches the compiled binary in memory — after `cargo build`, refresh daemon state only through backend-daemon identity custody, `MOLT_BACKEND_DAEMON=0`, or the custody-aware sentinel; never raw-kill daemon PIDs, Codex/Claude ancestry, parent shells, or watcher processes. (2) `cargo build` from the worktree with a RELATIVE `CARGO_TARGET_DIR` writes to the WORKTREE's `target/`, but `python3 -m molt` is editable-installed from the MAIN repo and reads `/Users/adpena/Projects/molt/target/sessions/<id>/` — build with an ABSOLUTE `CARGO_TARGET_DIR=/Users/adpena/Projects/molt/target/sessions/<id>` (+ `--manifest-path <worktree>/Cargo.toml`). (3) custom diagnostic env vars do NOT reach the codegen worker unless added to the CLI `_BACKEND_REQUEST_ENV_KNOBS` allow-list (`src/molt/cli.py:174`); use a sentinel FILE (`/tmp/...`) inside the pass, or an already-allow-listed var (`MOLT_DUMP_IR`, `MOLT_DEBUG_ARTIFACT_DIR`, `MOLT_DEBUG_SUBSCRIPT`, `MOLT_DEBUG_DECREF_ZERO`). Activation stays a 2-line `build_default_pipeline` append + the +2 pinned-pass-name entries + `stats.len()` 28→30 once (C) is fixed and the full corpus is clean (native AND llvm) under `MOLT_ASSERT_NO_LEAK=1`.

> **ACTIVATION FINDING #4 (2026-06-06, drop-induced call-lowering session) — HISTORICAL / SUPERSEDED.** Finding #5 below determined that the apparent third stdlib-module-init miscompile was the stale stdlib-cache confound, not a current compiler bug. Keep this block only as provenance for the two fixed bugs and the invalidated hypothesis. This session's wired-corpus delta on `tests/differential/basic`: finding-3C 13-case set went **9/13 → 10/13** with the two fixes below; `m2_modlevel.py` (the minimal `class C: def f(self): return 5; print(C().f())` method call) went **abort → pass**; `import contextlib` went **TypeError → pass**.
>
> **(A) FIXED — finding #3C's headline `invalid object header before dec_ref` on METHOD calls was a CallArgs-builder DOUBLE-FREE, NOT a closure-env confusion.** Root cause, CLIF-confirmed: the un-fused `obj.method(args)` idiom lowers (in `lower_to_simple`) to `b = callargs_new; r = call_bind(callee, b)`. `molt_call_bind_ic` (`call/bind.rs:3537`, via `PtrDropGuard::new(builder_ptr)`) **frees `b` internally**, regardless of normal/exception return. The TIR drop pass treated `b` as an ordinary dead temp (its last use is the `call_bind`) and inserted `DecRef(b)` after the call → a SECOND free of the `TYPE_ID_CALLARGS` object (`type_id=236`) → the abort. The runtime trace was unambiguous: `dec_ref_zero ptr=X type_id=236` (the call_bind's internal free) immediately followed by `invalid object header before dec_ref ptr=X` (the inserted DecRef hitting freed memory). **Why it surfaced now (and only via drops):** the inserted `DecRef(b)` is a SECOND read of `b`, which defeated the since-retired `fuse_method_dispatch`'s single-use gate (`passes.rs:1660`, `fuse_count_value_reads(b)!=1`; HF-216 replaced the pass with frontend method loads), so the fused alloc-free `call_method_ic` (which never materialised a builder) was NOT taken → the un-fused `call_bind` path runs WITH the double-free. **Fix (`tir/passes/drop_insertion.rs` `op_consumed_operand_root`):** a value whose last use is the CONSUMED callargs operand of `call_bind`/`call_indirect` (operand index 1, the last operand — matching the `molt_call_bind_ic(site, callee, builder)` ABI) transfers ownership to the op exactly like a `Return` value — no trailing `DecRef`. This is the §1.2 "Operands: takes-ownership" row, which the drop pass was missing (it only modeled Return/branch-arg transfer). `call_func`/`call_guarded`/`call`/`call_internal` build+consume their OWN builder internally (no pre-built builder operand) so they consume none of their TIR operands — verified. Regression test: `call_bind_callargs_operand_not_dropped`.
>
> **(B) FIXED — the `'object' object is not subscriptable` closure failures (`nonlocal_and_class_closure`, `import contextlib`) were a CROSS-BATCH closure-metadata REPLACE bug, exposed (not caused) by drops.** The native backend's per-call-site closure-env extraction (`function_compiler.rs` `call_guarded`/`call`/`call_internal`, "extract env from function object" → `molt_function_closure_bits(func_obj)` prepended as arg 0) fires only when `effective_closure_functions.contains(target)`. That set was computed by REPLACING the batch's local `func_new_closure` scan with `module_context.closure_functions` whenever a module context was present (`simple_backend.rs:3170`). But the module context is built ONCE per compilation unit — for the stdlib cache it is built from the STDLIB functions only (`main.rs:347` `stdlib_module_context`), so it does NOT contain a user/other-module closure. When a batch that DEFINES such a closure was compiled with that context set, the replace DROPPED the closure from the set → the call site skipped env extraction → the closure received a garbage/zero arg where its cell tuple belonged → `index(closure, 0)` raised. **Drops merely shifted function sizes enough to change which batch the code landed in / whether a module context was active** (dormant `import contextlib` lands the init in a `module_context=false` batch → local scan → works; wired it lands in a `module_context=true` batch → stdlib-only set → fails). `merge_function_arities`/`merge_function_has_ret` already UNION'd their maps for exactly this reason; the closure/task/leaf/return-alias sets did NOT — an asymmetry. **Fix (`simple_backend.rs` `merge_closure_functions`/`merge_task_kinds`/`merge_task_closure_sizes`/`merge_leaf_functions` + return-alias union):** every `effective_*` is now `module_context ∪ local_scan` (local wins on overlap). INERT for the existing dormant batching (the module context is already a superset there), so production-safe; it CLOSES the latent cross-batch closure bug regardless of drop activation. Regression test: `effective_metadata_unions_module_context_with_local_scan`. Verified: `import contextlib`/`m2`/the finding-3C closure shapes pass wired; `import asyncio`'s `nonlocal_basic` env extraction now resolves (`molt_function_closure_bits` returns the real `type_id=221` function).
>
> **(C) THE REMAINING BLOCKER — a SYSTEMIC, batch/context-sensitive drop-induced miscompile in stdlib MODULE-INIT.** With (A)+(B) wired, simple user programs (closures, classes, methods, decorators, properties, metaclasses, descriptors, `super().__new__`, `*args` wrappers, returned-and-called closures) ALL pass; but importing several real stdlib modules — `typing`, `warnings`, `re`, `collections`, `dataclasses`, `enum`, `string` (and therefore `asyncio`) — fails at IMPORT (module-init) time with the same `'object' object is not subscriptable`, key `0` (a closure cell-chain `index(x, 0)` reading an `object` whose `type_id` is GARBAGE and CHANGES per run = uninitialised/freed memory). `import contextlib`/`abc`/`_collections_abc`/`types`/`operator`/`keyword` PASS. **All of `typing`/`re`/`os`/`sys`/`_collections_abc`/`warnings` run their module-init through the drop pass (the stdlib-cache build runs the full TIR pipeline even with `skip_ir_passes=true`; ~893 functions).** **DISPROVEN hypotheses (do not re-chase):** NOT the CallArgs double-free (A fixed it, no abort here — this is a caught TypeError); NOT closure-env extraction (a `call_guarded` divergence audit on the failing `import string` showed ZERO sites with `in_closure_fns=true && in_local_envs=false`); NOT object stack-promotion (`object_new_bound_stack`→heap downgrade does NOT fix it); NOT the TIR inliner (historical inliner-disabled repro before rollback removal did not fix it); NOT a metadata REPLACE bug (all 7 `NativeBackendModuleContext` fields are now UNION'd). **Decisive evidence it is SYSTEMIC, not one bad function:** a clean drop-skip bisect over the full 893-function set — skipping the alphabetical FIRST half AND skipping the SECOND half BOTH still fail; no single function skip fixes `import string`, but skipping a whole MODULE prefix (`typing__`/`warnings__`) does. That signature = the drops change something GLOBAL (batch boundaries / leaf set / a cross-function invariant) so functions whose OWN drops are correct get miscompiled by a context shift. **NEXT (de-risked):** the bisect tooling is a 2-line revert away (a `/tmp/.../drop_skip.txt` substring-skip + a `drop_funcs.txt` dump at the top of `drop_insertion::run`). Reproduce reliably with `import warnings` or `import typing` ALONE (smallest failing units); ALWAYS `find ~/Library/Caches/molt -maxdepth 1 -name 'stdlib_shared_*' -delete` + kill the daemon before each build (the stdlib SHARED-OBJECT cache is NOT keyed on the backend binary and silently served stale drops — a major confound that cost much of this session; the per-function TIR cache `.molt_cache/<exe-mtime>/` IS keyed on the exe so it self-invalidates on rebuild). Then: dump the FAILING module-init function's final SimpleIR + post-opt CLIF WITH drops vs the dormant CLIF, and find the value-confusion — the prime suspect is a drop interacting with how a module-init closure cell (`list_new` cell → `tuple_new` closure → `func_new_closure`) is threaded across a megafunction-split chunk boundary or a batch boundary, such that a still-referenced cell/closure is stack-promoted or its slot reused. Until `import typing`/`warnings`/`re`/`collections`/`asyncio` are clean wired under `MOLT_ASSERT_NO_LEAK=1` (native AND llvm) across the full `tests/differential/basic` corpus, the two passes stay OUT of `build_default_pipeline`. Everything in (A)/(B) is on `main` behind the `drop_inserted` marker (inert while dormant); activation remains the 2-line pipeline append + the +2 pinned-pass-name entries + the `stats.len()` 28→30 assertion once (C) is fixed.

> **ACTIVATION FINDING #5 (2026-06-06, cache-confound-elimination session) — Finding #4(C)'s "SYSTEMIC stdlib-module-init miscompile" was 100% THE STALE-STDLIB-CACHE CONFOUND. It did NOT survive the cache fix. With trustworthy binary-keyed builds, `import typing`/`re`/`collections`/`warnings` ALL build+run byte-identical to CPython on native WIRED. NO real Finding-#4(C) miscompile exists.** Finding #4(C) itself flagged the confound ("the stdlib SHARED-OBJECT cache is NOT keyed on the backend binary and silently served stale drops — a major confound that cost much of this session") but treated it as a workflow nuisance to be hand-managed (`find ... -delete` + kill daemon before each build) rather than the *root cause* of the observed failures. It was the root cause.
>
> **(A) Backend executable cache custody.** Commit `c469c045d` added binary
> identity to the shared-stdlib, module and function object-cache keys. Its
> original path/mtime/size stamp was insufficient: same-size preserved-mtime
> rewrites could reuse old code. The September consolidation replaces that stamp
> with the shared stable executable-content authority for probe receipts,
> object-cache variants and daemon selection. Backend setup also carries the
> content-bound compiler fingerprint into the Rust TIR cache through the existing
> compile-local environment contract. Source identity still selects rebuilds;
> it is not a substitute for the binary's bytes. Exact-key sidecars/manifests
> govern reuse without destructive cache sweeps. Historical daemon logs and the
> original 18-test receipt describe the earlier fix, not current-source execution
> proof. Current regressions are in `test_cli_shared_stdlib_cache.py` and
> `test_cli_backend_binary_materialization.py`.
>
> **(B) WITH THE CONFOUND DEAD, RE-ESTABLISHED THE FAILING SET CLEANLY — IT WAS EMPTY (of real failures).** Native gate flipped ON locally (`target_uses_tir_drop_insertion` → `true`, the ONLY change activation needs — the restack `414e73831` already did the pipeline append + pinned-name entries + `stats.len()==30`). Then, on a clean drops-wired build:
> * **Finding #4(C)'s headline cases ALL PASS:** `import typing`/`re`/`collections`/`warnings` → byte-identical CPython, exit 0 (the `'object' object is not subscriptable` garbage-`type_id` error is GONE — it was the stale `.o`).
> * **Drops provably FIRE and CLOSE THE LEAK** (proof they are not silently skipped): `bigint_accumulator` n=1000 → `dealloc_bigint=3001` (every per-iter BigInt freed), `peak_rss=8 MB` (was the 297 MB leak). **30M-iter** bigint → `alloc=60000636 dealloc=60000007 dealloc_bigint=60000001`, `peak_rss=8 MB`, 3.35 s, exit 0 under `--rss-mb 64` + `MOLT_ASSERT_NO_LEAK=1`. `string_concat` → `dealloc_string=10001`, RSS-bounded (the 30M form is O(n²)-SLOW but RSS stays 14 MB — bounded, NOT leaking; not a drop issue). Memory corpus **14/14** (incl. every adversarial over-release regression: `alias_reassign_bigint`/`slice`/`conditional_del`, `generator_consumer_*`, `rc_sites_*`) under `--rss-mb 64`+`MOLT_ASSERT_NO_LEAK=1`.
> * **Compliance `pytest -n 4`: 46/46** byte-identical (curated CPython-semantic parity).
> * **Peel 9/9 native + 9/9 LLVM** (raw lane carries zero RC ops). **nested_try_handler_reraise + inline_llvm_module_phase_activation byte-identical on LLVM.** LLVM leak repros (bigint/string) leak-closed too. **Backend lib 1109 + runtime lib 628, 0 fail, 0 warnings.**
> * **ZERO drop-induced regressions** across the basic corpus files tested (≈180 unique, multiple partial sweeps). EVERY failure observed was verified PRE-EXISTING by building+running the SAME file on the DORMANT binary: the `async_*` cluster (~44 files — the drop pass correctly BAILS on `has_state_machine`/`has_exception_handlers`, so async coroutine/event-loop leaks+errors are identical wired vs dormant; e.g. `async_comprehensions` OOMs 137 BOTH ways), `attr_security` (a pre-existing `refcount underflow before dec_ref type_id=0` in the descriptor/`__getattr__` exception path — IDENTICAL wired+dormant, NOT drop-induced), `builtins_symbol_*` (pre-existing `_hashlib` chunk link failure + marked `# MOLT_META: expect_fail=molt` → xfail), `dict_subclass_slots_weakref_ref` (pre-existing dict-subclass-`__slots__` frontend layout-size assert), exec/eval (xfail by design).
>
> **(C) WHAT IS NOT DONE — the ONE remaining activation gate: a single CLEAN full ~796-file `tests/differential/basic` sweep (wired no-worse vs dormant) + its formal dormant diff. Blocked by TWO environment/tooling confounds (NOT drop-pass issues), both of which the next session MUST defeat before trusting a corpus result:**
>
> **Confound 1 — SIGURG process-kill.** The molt daemon's tokio runtime delivers `SIGURG` that hard-kills any long-running multi-build harness: `molt_diff.py` dies (~file 25-200), standalone Python scripts die even with `signal(SIGURG, SIG_IGN)` + `nohup`, bash task-wrappers die even with `trap '' URG`, and even a `pytest -n 6` process that SURVIVES SIGURG for ~590/796 files eventually dies before writing its `--junitxml`. Only (i) SHORT bash loops (<~3 min — the 14-file memory corpus + 9-file peel completed), (ii) SHORT `pytest -n` runs (compliance's 46 tests / 114 s completed), and (iii) single `molt build` commands reliably survive.
>
> **Confound 2 (NEWLY FOUND, the more dangerous one) — per-file BUILD-CONTEXT DRIFT poisons mass comparison.** Binaries built across a long mass run do NOT have a stable feature surface: e.g. `bytes_codec` (imports `molt_msgpack`/`molt_cbor`) built by the pytest mass-run raised `NotImplementedError: msgpack requires stdlib_serialization feature` and was flagged a wired FAIL, while a FRESH `molt build` of the same file (identical flags) matches CPython (exit 1) on BOTH wired AND dormant — the mass-built binary was byte-DIFFERENT from the fresh one (`stdlib_serialization` feature state differed). So a "wired-fail / dormant-pass" delta computed from mass-built binaries is a FALSE REGRESSION. **`bytes_codec` is NOT a drop regression** — it was the only "regression" the mass triage surfaced, and it evaporated under fresh identical builds. LESSON: the corpus gate MUST build each file FRESH with identical flags on both wired and dormant in the SAME run, and compare per-file; never compare mass-built binaries from different runs/contexts.
>
> **What WAS reliably established (fresh, identical-flag, single-file builds — the trustworthy method):** the 2 corpus UAFs are BOTH pre-existing — `attr_security` (`refcount underflow before dec_ref type_id=0`, descriptor/`__getattr__` exception path) and `memoryview_format_codes` (`invalid object header before dec_ref type_id=1599684946`, memoryview lifetime) fail IDENTICALLY wired+dormant on fresh builds. Plus the ~30-40 fresh single-file triages in (B) (async cluster, dict_subclass, builtin_numeric_ops, descriptor_delete, container_mutation, …) were all pre-existing, and `bytes_codec` is a non-regression. ZERO drop-induced regressions found by any TRUSTWORTHY (fresh-build) comparison.
>
> **Current activation status (2026-06-20): NativeCranelift now participates in
> `target_uses_tir_drop_insertion` with LLVM/WASM/Luau.** The old false-to-true
> activation flip is closed; the remaining gate is broader native legacy-RC
> deletion and full ownership-surface proof. Any deletion of native automatic
> temp-RC/value-tracking lanes still needs a fresh corpus harness that builds
> each file with identical flags, applies the xfail overlay, survives SIGURG via
> short batches or forked tests, and emits zero wired-fail/dormant-pass deltas
> plus zero new `invalid object header`/`refcount underflow` UAFs under
> `MOLT_ASSERT_NO_LEAK=1`.

### 4.2 LLVM Backend

`OpCode::DecRef` lowers in `llvm_backend/lowering.rs:1275-1287` to `molt_dec_ref_obj`. Already wired, no new code needed.

### 4.3 Deleted hand-written WASM code generator

The deleted hand-written WASM code generator goes through the TIR→LIR→lower_to_wasm pipeline. `OpCode::DecRef` must be wired in `tir/lower_to_wasm.rs`. This is the only backend that requires new code for the DecRef opcode (the LIR path currently does not list DecRef in its opcode lowering). The LIR already carries TIR ops through (`LirOp::tir_op` in `lir.rs:52-55`); the WASM lowering must emit a call to `molt_dec_ref_obj` for `DecRef` ops in the LIR stream.

### 4.4 Luau Backend (no-op)

Luau is GC-managed. All `DecRef` ops are no-ops on the Luau target. The Luau lowering path must recognize `OpCode::DecRef`/`OpCode::IncRef` and emit no instructions. This prevents "unknown opcode" panics if the Luau backend encounters TIR produced by the common pipeline.

---

## 5. Verification and Observability Layer

### 5.1 DEALLOC_COUNT Runtime Counter

Add a `DEALLOC_COUNT: AtomicU64` static to `runtime/molt-runtime/src/constants.rs` alongside the existing `ALLOC_COUNT` (line 88). Also add `DEALLOC_BYTES_TOTAL: AtomicU64` and per-type `DEALLOC_<TYPE>_COUNT` entries mirroring the alloc counters.

The dealloc counter must be incremented in `dec_ref_ptr` in `object/mod.rs` at line 1812, inside the `if prev == 1 { ... }` block (the zero-transition — this is the actual deallocation path). Specifically, after `MoltRefCount::acquire_fence()` at line 1821, before the type-dispatch match at line 1887:

```rust
// In dec_ref_ptr, after acquire_fence() at the prev==1 transition:
profile_hit(py, &DEALLOC_COUNT);
profile_hit_bytes(py, &DEALLOC_BYTES_TOTAL, total_size_from_header(header, ptr) as u64);
profile_dealloc_type(py, type_id);
```

### 5.2 End-of-Process Leak Report

Under `MOLT_PROFILE=1`, the existing profile dump (`state/lifecycle.rs` or wherever `ALLOC_COUNT` is printed) must emit:

```
[MOLT_PROFILE] alloc_count=N dealloc_count=M live_objects=(N-M) alloc_bytes=X dealloc_bytes=Y live_bytes=(X-Y)
[MOLT_PROFILE] LEAK WARNING: (N-M) objects not freed at process exit (expected_live=<bootstrap_constant>)
```

`expected_live` is the count of immortal bootstrap objects (module dict, builtin types, etc.) that legitimately survive to process exit. This value is measured at the end of Phase 1 testing and encoded as a test constant.

### 5.3 Differential Harness Mode

Add a `MOLT_ASSERT_NO_LEAK=1` environment variable that at process exit asserts:

```rust
dealloc_count + expected_live_constant == alloc_count
```

If this assertion fails, print the per-type breakdown and abort. This gate is used in the regression test suite.

### 5.4 Regression Test Corpus

Create `tests/differential/memory/` with the verified repro cases from the bug evidence:

- `bigint_accumulator.py` — BigInt accumulator loop, n=1000, assert RSS < 5 MB (run via `safe_run.py --rss-mb 10`).
- `string_concat.py` — string concat loop, n=10000, assert RSS < 20 MB.
- `fib_bigint.py` — fib(20000), assert RSS < 50 MB.
- `list_comprehension.py` — `[x*2 for x in range(10000)]`, assert RSS < 5 MB.
- Each test also sets `MOLT_ASSERT_NO_LEAK=1` and asserts exit code 0.

These tests become continuous gates: any regression in drop insertion or refcount_elim that re-introduces a leak will OOM the `safe_run.py` cap and produce an exit code 137 (RSS cap hit) or fail the `MOLT_ASSERT_NO_LEAK` assertion.

---

## 6. Phase-by-Phase Implementation Plan

Each phase is a complete structural piece. No phase may be committed in a state that leaves the codebase with more leak categories than before. The invariant: after each phase, `MOLT_ASSERT_NO_LEAK` passes on the phase's test corpus.

### Phase 1: Runtime Observability and Test Infrastructure

**Scope**: No compiler changes. Runtime-only. Sets up the measurement layer so all subsequent phases are verifiable.

Files to create/modify:

- `runtime/molt-runtime/src/constants.rs:88` — add `DEALLOC_COUNT`, `DEALLOC_BYTES_TOTAL`, `DEALLOC_OBJECT_COUNT`, `DEALLOC_BIGINT_COUNT`, `DEALLOC_STRING_COUNT`, `DEALLOC_DICT_COUNT`, `DEALLOC_TUPLE_COUNT`.
- `runtime/molt-runtime/src/object/mod.rs:1821` — in `dec_ref_ptr`, at the `prev==1` branch (just before the `maybe_run_object_finalizer` call at `:1883`), increment `DEALLOC_COUNT` and `DEALLOC_BYTES_TOTAL` using `profile_hit`.
- Add `profile_dealloc_type` function mirroring `profile_alloc_type` (`:1250`), called from the same point.
- Wherever `MOLT_PROFILE` output is printed (search for the profile dump in `state/lifecycle.rs` or `lib.rs`), add the leak report section.
- Add `MOLT_ASSERT_NO_LEAK` check at process exit in the same lifecycle site.
- Create `tests/differential/memory/` directory and the four test files above.

**Test specification (Phase 1 gates)**:
- `cargo test -p molt-backend -- memory` — all four differential/memory tests pass with `safe_run.py --rss-mb 20` cap (they will OOM or trip `MOLT_ASSERT_NO_LEAK` before this pass is built — that is expected and is the measured baseline).
- `MOLT_PROFILE=1 molt run tests/differential/memory/bigint_accumulator.py` prints `alloc_count` and `dealloc_count`. At this stage `dealloc_count` is near-zero; this is documented as the pre-fix baseline.
- No regression in any existing test (0 new failures).

**Phase 1 is complete when**: the counters are in place, leak reporting prints, and the test corpus is checked in (tests will fail until Phase 3; that is acceptable — but see the project skipped-test policy: the corpus lands WITH Phase 3 if red tests cannot land).

### Phase 2: TIR Liveness Analysis Primitive

**Scope**: Implement `TirLiveness` as a new `Analysis` registered with `AnalysisId::Liveness` in `tir/analysis/mod.rs`. This is a read-only analysis; it does not modify IR.

Files to create/modify:

- `runtime/molt-passes/src/tir/analysis/mod.rs` — add `AnalysisId::Liveness` to the enum and `ALL` array. Implement `Analysis for TirLiveness`.
- `runtime/molt-passes/src/tir/passes/liveness.rs` (new file) — implement `TirLiveness`:
  - Struct fields: `pub live_in: HashMap<BlockId, HashSet<ValueId>>`, `pub live_out: HashMap<BlockId, HashSet<ValueId>>`.
  - Compute using backward dataflow: iterate until fixpoint; seed with `LiveOut[exits] = {}`.
  - Exclude `Repr::RawI64Safe`/`Bool`/`FloatUnboxed` values from the live sets.
  - `CFG_SENSITIVE`: `true`.
  - Public query: `fn is_live_in(&self, block: BlockId, val: ValueId) -> bool`.
  - Public query: `fn last_use_in_block(&self, block: &TirBlock, val: ValueId) -> Option<usize>` — returns the index of the last op that uses `val` in this block (or `None` if not used in this block at all).
- `runtime/molt-passes/src/tir/passes/mod.rs` — add `pub mod liveness;`.

**Test specification (Phase 2 gates)**:
- Unit tests in `liveness.rs`:
  - Straight-line block: value used at op I and not after → `last_use_in_block` returns `Some(I)`.
  - Value used in both branches of a CondBranch and live-out → stays in live_out of the block.
  - Loop carried value: live-in at header, live-out via back-edge.
  - Raw i64 value: excluded from live sets even when used.
  - Generator yield: value used after yield is live-in to resume block.
- `cargo test -p molt-backend -- liveness` — all unit tests pass.

### Phase 3: Core DropInsertion Pass

**Scope**: The main structural work. Implement `DropInsertion` as a `TirPass` with `Mutates::OpsOnly`.

Files to create/modify:

- `runtime/molt-passes/src/tir/passes/drop_insertion.rs` (new file):
  - `pub fn run(func: &mut TirFunction, am: &mut AnalysisManager, repr_map: Option<&HashMap<ValueId, Repr>>) -> PassStats`
  - Consumes: `TirLiveness`, `ImmediateDoms`, `PredMap`, `LoopForest`, `AliasAnalysis` (from am), repr_map parameter.
  - Straight-line placement: for each block, walk ops, identify last-use positions, insert `DecRef` after last use.
  - Successor-edge placement: for each block-exit edge where a value V is live-in to the predecessor but not live-in to the target successor AND V is not passed as a branch argument to that successor — insert `DecRef(V)` at the end of the current block before the terminator. When the CondBranch has two successors with different dead-value sets, use the "before-the-terminator" insertion for values that die on ALL successors (common-prefix), and for values that die only on one successor, insert after the terminator switch by placing them at the start of the successor block (this keeps the pass OpsOnly — no edge-splitting).
  - Loop-exit placement: detect loop exit edges using `LoopForest`. For phi values that are the back-edge carrier (last live use at the back-edge branch), insert `DecRef` before the loop-exit branch.
  - Suspension handling: normalize activation exits before ownership analysis; explicit closure storage owns persistence and ordinary Return rules transfer/release invocation references (section 2.9).
  - Owned allocations: preserve root/alias/CFG final drops; reject unsupported raw and class-frame compiler operations before emission.
  - Borrow inference: if V's only remaining use after the drop candidate is as an operand to a `Call`/`CallMethod`/`CallBuiltin` where V is dead after the call, and no IncRef is needed (no heap-exposing barrier between definition and call), skip the IncRef+DecRef pair entirely.
  - Set `func.attrs.insert("drop_inserted", AttrValue::Bool(true))` for every non-bailed full-function analysis, even when no physical `DecRef`/`IncRef` is inserted; report this as `PassStats.attrs_changed` so pass-manager snapshot restore preserves metadata-only RC authority changes.
  - Mutation class: `Cfg`, because mixed-ownership phi retains may split critical edges.
- `runtime/molt-passes/src/tir/passes/mod.rs` — add `pub mod drop_insertion;`.
- `runtime/molt-passes/src/tir/pass_manager.rs` — add two new pass slots at the end of `build_default_pipeline`:
  1. `pass("drop_insertion", OpsOnly, ...)` — inserts DecRef/IncRef.
  2. `pass("refcount_elim_post", OpsOnly, ...)` — runs refcount_elim again after insertion.
- `runtime/molt-backend/src/native_backend/function_compiler.rs:3577` — inside the `loop_reassign_old_val` computation, add the guard:
  ```rust
  && !func_ir.attrs.contains_key("drop_inserted")
  ```
  This disables the ad-hoc loop-body dec-ref path for functions processed by the TIR drop pass, preventing double-drop.

**Test specification (Phase 3 gates)**:
- Unit tests in `drop_insertion.rs`:
  - Straight-line temp: `v1 = Add(a, b); v2 = Add(v1, c); Return(v2)` → `DecRef(v1)` inserted after `v2`'s definition (v1 is dead after that point).
  - Loop accumulator: verify `DecRef(old_total)` inserted before back-edge branch and `DecRef(total_final)` at loop exit.
  - Exception path: value live at throw site is dropped on both normal and handler paths.
  - Raw i64 value: zero DecRef ops inserted.
  - Heap allocation: root/alias/CFG final drops survive; unsupported compiler frame/raw-stack operations: explicit admission failure.
  - Generator yield: `IncRef(V)` inserted before yield for live-across value.
  - Borrow inference: last-use-is-call-arg → no IncRef+DecRef pair.
- Integration tests:
  - `tests/differential/memory/bigint_accumulator.py` with `MOLT_ASSERT_NO_LEAK=1` — passes.
  - `tests/differential/memory/string_concat.py` with `safe_run.py --rss-mb 20` — exits 0, not 137.
  - All existing backend lib tests pass.
  - All 46 compliance tests pass byte-identically.
  - `MOLT_PROFILE=1` shows `dealloc_count ≈ alloc_count - expected_live` on each test.
- Performance smoke test: `bench_sum` runtime within 5% of pre-patch baseline (raw loop, zero new ops).

### Phase 4: Deleted hand-written WASM code generator Wiring

**Scope**: Wire `OpCode::DecRef` (and `IncRef`) in `tir/lower_to_wasm.rs`. Wire `OpCode::DecRef`/`IncRef` as Luau no-ops.

Files to create/modify:

- `runtime/molt-tir/src/tir/lower_to_wasm.rs` — add handling for `OpCode::DecRef`: emit a call to `molt_dec_ref_obj` (the WASM import already exists for it). Add `OpCode::IncRef`: emit `molt_inc_ref_obj`. The LIR path already carries TIR ops in `LirOp::tir_op`; the WASM lowering function must pattern-match them.
- Luau lowering (wherever OpCode→Luau emission happens): recognize `OpCode::DecRef`/`IncRef` and emit nothing (comment "GC-managed target").
- Remove/disable the SimpleIR native-backend loop-reassign dec-ref path for `drop_inserted` functions (if not already done in Phase 3 — move here if Phase 3 scoping deferred it).

**Test specification (Phase 4 gates)**:
- `tests/differential/memory/bigint_accumulator.py` on WASM target: `MOLT_ASSERT_NO_LEAK=1` passes (requires WASM profile counter support; if not available, use RSS cap).
- All existing deleted WASM code generator lib tests pass.
- `tests/differential/memory/string_concat.py` on WASM: no OOM.

### Phase 5: Legacy SimpleIR Drop Path Unification

**Scope**: Delete the ad-hoc loop-body-reassignment dec-ref in `function_compiler.rs:3566-3628` (the `loop_reassign_old_val` path) and the `compute_rc_coalesce_skips` SimpleIR-level pass in `passes.rs:845`. Replace them entirely with the TIR drop pass. Ensure the `rc_coalescing` SimpleIR pass (`passes.rs:997`) is also retired or subsumed.

This phase requires verifying that every shape previously handled by the SimpleIR paths is now covered by the TIR pass. The test suite (the full differential corpus) is the validation.

Files to modify:

- `runtime/molt-backend/src/native_backend/function_compiler.rs` — delete `loop_reassign_old_val` block and all references to `rc_skip_dec`.
- `runtime/molt-backend/src/passes.rs` — delete `compute_rc_coalesce_skips` and `rc_coalescing`.
- Update all call sites of deleted functions; ensure no compilation errors.

**Test specification (Phase 5 gates)**:
- All backend lib tests pass after deletion (no regression).
- All differential/memory tests still pass.
- `dealloc_count ≈ alloc_count - expected_live` holds across the test corpus — the TIR pass covered every shape the old paths handled.
- No new `clippy` warnings (the deleted code had `#[allow(dead_code)]` suppressors that must be removed).

---

## 7. New File / Modification Map

| File | Action | Key change |
|---|---|---|
| `runtime/molt-runtime/src/constants.rs` | Modify | Add `DEALLOC_COUNT`, `DEALLOC_BYTES_TOTAL`, per-type dealloc counters after line 95 |
| `runtime/molt-runtime/src/object/mod.rs` | Modify | Increment dealloc counters at line 1821 (the `prev==1` branch in `dec_ref_ptr`) |
| `runtime/molt-passes/src/tir/passes/liveness.rs` | Create | `TirLiveness` analysis — backward dataflow liveness |
| `runtime/molt-passes/src/tir/analysis/mod.rs` | Modify | Add `AnalysisId::Liveness`, register `TirLiveness` |
| `runtime/molt-passes/src/tir/passes/drop_insertion.rs` | Create | `DropInsertion` pass — core of this substrate |
| `runtime/molt-passes/src/tir/passes/mod.rs` | Modify | Add `pub mod liveness; pub mod drop_insertion;` |
| `runtime/molt-passes/src/tir/pass_manager.rs` | Modify | Append `drop_insertion` + `refcount_elim_post` to `build_default_pipeline` |
| `runtime/molt-tir/src/tir/lower_to_wasm.rs` | Modify | Wire `OpCode::DecRef`/`IncRef` |
| `runtime/molt-backend/src/native_backend/function_compiler.rs` | Modify | Guard `loop_reassign_old_val` with `!drop_inserted`; Phase 5: delete the block |
| `runtime/molt-backend/src/passes.rs` | Modify (Phase 5) | Delete `compute_rc_coalesce_skips`, `rc_coalescing` |
| `tests/differential/memory/*.py` | Create | Four regression tests |

---

## 8. Data Flow — Complete Path for a BigInt Accumulator

```
Python source:
  total = 0
  while i < n:
      total = total + i

TIR (pre-drop-insertion, post-optimization):
  bb0 (entry):
    total_init = ConstInt(0)          // inline, no heap
    branch bb_header(total_init)

  bb_header(total: DynBox/MaybeBigInt):
    cond = Lt(i, n)
    CondBranch(cond, bb_body, bb_exit)

  bb_body:
    new_total = Add(total, i)         // Owned (new BigInt allocation)
    // i incremented...
    branch bb_header(new_total)       // old total no longer needed here

  bb_exit:
    Return(total)

TIR (post-drop-insertion):
  bb_body:
    new_total = Add(total, i)         // Owned
    DecRef(total)                     // total from previous iteration — last use was Add
    branch bb_header(new_total)

  bb_exit:
    Return(total)                     // consumed by the return ABI; caller dec-refs
```

The per-iteration flow: each `Add` creates a new owned BigInt, the previous one is DecRef'd before the back-edge, so at most one BigInt is alive per iteration. RSS is bounded by O(size-of-one-BigInt) regardless of iteration count.

---

## 9. Risk Register

### R1: Double-drop from loop_reassign_old_val

**Risk**: The SimpleIR-level loop-reassign dec-ref (`function_compiler.rs:3566`) fires on the same value as the TIR drop pass, producing two `DecRef`s on the same object → refcount underflow → use-after-free or abort at `dec_ref_ptr:1764`.

**Treatment**: The guard `!drop_inserted` (Phase 3, `function_compiler.rs:3581`) disables the SimpleIR path for TIR-processed functions. This guard must be in place before the TIR drop pass is enabled in the pipeline. The check is on `func_ir.attrs.contains_key("drop_inserted")` where `func_ir` is the SimpleIR representation — the attr must round-trip through `lower_to_simple`. Verify the attr survives the TIR→SimpleIR conversion by checking that `lower_to_simple.rs` copies function-level attrs.

**Residual risk**: If `lower_to_simple` does not copy function attrs, the guard fails silently. Mitigation: add an explicit attr passthrough in `lower_to_simple`, add a test asserting the attr round-trips.

### R2: Exception-path double-ownership

**Risk**: A value V is dropped on the normal path but not the exception path (or vice versa), leaving a dangling reference or a leak on the exception path.

**Treatment**: The liveness analysis includes exception successor edges. `CheckException` op at position I has two successors: the normal continuation block and the handler block. V is live-in to the handler if V is used in any handler-reachable op. The drop pass inserts DecRef for V on each path where V dies. Validated by the exception-path unit test in Phase 3.

### R3: The checked fast loop receives spurious DecRef

**Risk**: The checked fast loop (`checked_int_loops`) emits `CheckedAdd` ops whose integer results are `RawI64FullDeopt` and whose overflow results are Bool. If the repr filter misclassifies either slot, a raw register gets passed to `molt_dec_ref_obj` → type confusion / crash.

**Treatment**: Liveness projects the shared carrier map and exact None provenance through `non_heap_values_for`; it has no separate by-type raw-scalar classifier. Result-slot and executable-phi regressions cover the checked fast path and annotation/subclass negatives. Performance claims still require a source-bound benchmark receipt.

### R4: Confusing frame storage and invocation ownership

**Risk**: An SSA retain without an explicit closure store leaks or leaves a
resume path without a defined value; releasing a frame slot as an invocation
temporary can instead cause a use-after-free.

**Treatment**: Explicit closure storage owns persistence, activation exits are
ordinary returns, and shared program-point availability admits RC operations
only where their operands are defined and initialized. Section 2.9 describes
the shared contract. Target execution must cover yield, pending/ready waits,
exception restoration, and frame close.

### R5: ConstBigInt materialization leaks on multiple calls

**Risk**: `ConstBigInt` materializes a BigInt heap object on each function call. If the function is called in a loop and the constant is dead after each call, each call leaks one BigInt.

**Treatment**: `ConstBigInt` results are classified Owned (§1.4) and the drop pass inserts a DecRef at their last use. Cache and frame anchors have separate finite owners; every executed result receives its own reference. Hoisting never exempts a result from normal drops or makes a payload immortal.

### R6: Scoped storage mistaken for immortal ownership

**Risk**: Erasing candidate RC leaks heap realizations and loses captured/class
ownership; immortal native frames can retain a dangling borrowed class.

**Treatment**: Candidate results are boxed owned values on every target. The
runtime's scoped-storage flag separates storage reclamation from normal terminal
edge release. Compiler escape/destruction proofs ensure every owner dies before
scope exit and destruction cannot expose frame storage. Heap-valued/unknown
field graphs remain ineligible for frame promotion. Scoped runtime constructors
still enroll and publish through normal GC, and collection/destruction untracks
them before their caller reclaims backing storage.

### R7: matches!-oracle silent miscompile for new opcodes

**Risk**: A pass-local opcode allowlist can silently omit callbacks or throwing
constructors, removing exception checks or owned releases when a new operation
is introduced.

**Treatment**: `op_kinds.toml` and its validated generated projections own effects,
operand roles, allocation classes, and callback admission. Passes consume the
shared operation-level effects with exact producer facts; annotations and opcode
spelling alone cannot discharge dynamic effects. Constructor exception-retention
tests and generator synchronization guard this boundary.

---

## 10. Non-Goals and Deferred Items

### 10.1 Reference Cycle Collection

The drop-insertion pass releases ordinary owners; it does not itself reclaim
self-sustaining cycles. The runtime cycle collector lives in
`runtime/molt-runtime/src/object/gc.rs`, sharing the generated heap-kind edge and
publication policies with terminal RC release. Changes to container ownership
must preserve that shared traversal contract; Molt is not an RC-only runtime.

### 10.2 Constant-Pool Optimization

`ConstStr`/`ConstBytes`/`ConstBigInt` results remain Owned and dropped at last use. Future constant-pool or borrowed-result optimizations require explicit lifetime/escape proof and finite pool teardown; immortality is not a substitute for that proof.

### 10.3 Perceus Reuse-Token Emission

No reuse-token ABI or annotation pass exists. A future implementation must introduce its IR,
lowering, and safe runtime mechanism together, with BigInt allocation-count evidence and explicit
weakref/finalizer exclusions. This remains design work rather than dormant executable authority.

### 10.4 InterProcedural RC Analysis

The drop pass operates per-function. Whole-program RC elision (e.g., a function that always returns a unique owned value could transfer ownership to the caller without the caller inc-ref'ing) requires inter-procedural analysis. This is future work after the inliner activation (E1 phase-e).

### 10.5 Incremental Pipeline Integration with run_module_pipeline

The TIR inliner (E1) activates via `run_module_pipeline`, which is currently test-only. When E1 activates production codegen through the inlined `TirModule`, the drop insertion pass must run over the *inlined* function (not the pre-inline stubs). The pass ordering: `run_module_pipeline` → `drop_insertion` → `lower_to_simple`. This ordering is already correct if the drop pass is in `build_default_pipeline` (which runs inside `run_pipeline`, called per-function). No special handling needed — the per-function pipeline runs on whatever TirFunction it receives, whether inlined or not.

---

## Key file anchors

The phase narratives above retain historical observations; use these current
authorities instead of their historical monolith paths or line numbers.

- Tagged runtime RC entrypoints: `runtime/molt-runtime/src/object/ops.rs`
- Operation contracts: `runtime/molt-ir/src/tir/op_kinds.toml`
- Representation lattice and proof map: `runtime/molt-ir/src/repr.rs`, `runtime/molt-passes/src/representation_facts.rs`
- Liveness/non-heap projection: `runtime/molt-passes/src/tir/passes/liveness/raw.rs`
- Drop insertion and RC elimination: `runtime/molt-passes/src/tir/passes/drop_insertion/`, `runtime/molt-passes/src/tir/passes/refcount_elim/`
- A replaced result keeps its owner: `runtime/molt-passes/src/tir/passes/ownership_lattice_min/replacement.rs`
- Effect and alias consumers: `runtime/molt-passes/src/tir/passes/effects.rs`, `runtime/molt-passes/src/tir/passes/alias_analysis/`
- Pipeline: `runtime/molt-passes/src/tir/pass_manager.rs`
- Shared dispatch: `runtime/molt-backend-native/src/codegen_ssa/walk.rs`
- SimpleIR transport: `runtime/molt-passes/src/tir/lower_to_simple/`
- Cranelift RC emission: `runtime/molt-backend-native/src/native_backend/simple_backend/refcount.rs`
- Future reuse/FBIP design: `docs/design/foundation/27_perceus_borrow_inference.md`


The historical leaf union above is superseded by final-body callback facts.
`NativeBackendModuleContext` transports source ABI and callable metadata only;
it is frozen before workers finalize lifetimes and carries no leaf claims.
Each native worker always computes its leaf set after lifetime finalization
from the shared operation/terminator callback-site analysis. Native leaf
admission additionally requires the full `drop_inserted` authority fact on the
same body, which disables legacy native cleanup; the exception-region-only
marker does not qualify. Cross-object
targets retain recursion guards without a final-body proof. The closure/task
metadata union remains; the stale pre-drop leaf authority has been deleted.
