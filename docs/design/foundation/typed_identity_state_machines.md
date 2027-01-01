# Typed identity, state machines and formalization

**Status:** standing engineering rule (owner, 2026-10-29: "Typing and state
machines and formalization are our friends"). AGENTS.md states it in one line
and points here. Every subsystem design applies it before code.

## Why

Most open findings trace to one of three missing structures. A missing type
lets a stale consumer compile (string op kinds, name-matched exceptions,
untyped optimization gates). A missing state machine lets a reader see a
half-finished state (HF-583: image selection read a provisioning in flight).
A missing proof lets a rewrite or a pass drift from the semantics (HF-214
unchecked rewrites, HF-573 passes that never fire, HF-572's prose exit
condition). Each structure turns a class of defects into a compile error, an
unrepresentable state or a failed check.

## Typed identity

One declarative source generates a closed type; exhaustive Rust matches and
`Literal` types under `ty` reject a stale consumer. A source-scraping audit is
a bridge: retire it when the type enforces the same fact.

| Identity | Source | State |
| --- | --- | --- |
| Op kinds | `runtime/molt-ir/src/tir/op_kinds.toml` | Rust `OpKind` (HF-197 step 4a) and Python `FrontendOpKind`, `WireOpKind` (step 4b) landed |
| Runtime functions | [Runtime-call contract](77_architecture_convergence.md#generated-runtime-call-contract-hf-485-hf-384-hf-571) | Boxed `RuntimeFn` and staged `RuntimeCall` generated; remaining families/imports follow the contract's stages |
| Exceptions | `runtime/exception_kinds.toml` | `BuiltinExc`, `ModuleExc`, `ExcKind` landed (HF-207); remaining edges HF-560 |
| Compiled-code symbols | `src/molt/compiled_symbols.py`; program entries from `runtime_abi.toml` `compiled_entries` | One spelling (`pyinit.`, `py.`, `pywrap.`) disjoint from every runtime identifier, checked by `tools/wasm_abi_gen/execution_context.py`; function records carry `module` |
| Runtime callables | `runtime/runtime_abi.toml` callable `[[import]]` and `[[runtime_callable]]` rows plus manifest intrinsics, one catalog in `tools/wasm_abi_gen/runtime_callables.py` | `RuntimeCallable` (molt-codegen-abi): a name-derived key per callable; `fn_ref!`/`fn_key!` name a variant; no runtime callable is published by address (HF-881, landed) |
| Runtime names | `runtime/molt-ir/src/tir/runtime_names.toml` | [`NameId`](../runtime_names.md) migrates complete runtime consumer families (HF-653) |
| Op facts and attribute keys | op-kind registry | open (HF-202) |
| Decorators | binding flow | open (HF-203) |
| Findings | ledger | keys read at import by `tests/findings`; collection refuses an unknown or closed key (HF-1626) |
| Capability tiers | `runtime/host_capabilities.toml` | generated tier table landed |
| Environment variables | `src/molt/environment_registry.toml` | registry landed |
| Storage classes | storage authority | planned (HF-582) |
| Optimization gates | gate names its owning open finding | proposed (family P) |

Prior art: MLIR ODS generates op classes; Cranelift's meta crate generates
`Opcode`; CPython generates `Include/internal/pycore_opcode_metadata.h` and
`Lib/_opcode_metadata.py` from `Python/bytecodes.c`; rustc matches closed MIR
enums.

## Typed state machines

A lifecycle moves through explicit states by exhaustive, atomic, recorded
transitions. An invalid state cannot be represented; a reader sees only a
published state; a transition happens under the lock that owns the state.

| Lifecycle | States today | Owner |
| --- | --- | --- |
| Lane | coordination record status | `tools/molt_dev.py lane`, family R |
| Landing request | queue result files | landing queue, family R |
| Development image | provisioning record, selection record | HF-583 |
| Process custody | guard records | V1-12, family R |
| Generator and coroutine frames | typed suspension slots | `docs/design/typed_suspension_state_machines.md` |
| Runtime initialization | frozen at Ready | runtime |
| Storage retention | none yet | HF-582 |
| Release | release exit, H0, publication | `tools/release_exit_gate.py` |

Prior art: Rust's typestate pattern and exhaustive enums; Erlang/OTP
`gen_statem`; Harel statecharts; TLA+ specifications model-checked for
distributed protocols; CPython 3.11+ frame states (`FRAME_CREATED`,
`FRAME_SUSPENDED`, `FRAME_EXECUTING`, `FRAME_COMPLETED`, `FRAME_CLEARED`).

### Implicit state machines (owner direction, 2026-11-30, HF-1030)

Owner direction: "address all implicit state machines." An implicit state
machine is a lifecycle encoded as booleans, options, tuples, string literals
or the location of a file instead of one closed state type.

Each of these on 2026-11-30 caused a defect:

| Lifecycle | Encoded as | Defect |
| --- | --- | --- |
| Selected kache daemon | No record; daemons come and go | Compiles fail mid-flight (HF-1028) |
| Build artifact | The location of its record | A root rebind hid the farm-run records, and the farm filled |
| Hot-state binding | Record replaced in place; no draining state | A rebind broke a running landing |
| Lane | Status plus "landed but kept" | Manual retirement |
| Closed-read analysis | A `(set, bool)` tuple | Should be a `Fresh` / `Observable` lattice |

Census, 2026-11-30:

- 71 Python files write lifecycle states as string literals (`"status"`,
  `"state"`, `"phase"`, `"stage"`), led by `temporary_artifacts` (`blocked`,
  `reclaimed`, `retained`, `indeterminate`) and the cargo cache custody
  (`sealed`, `unsealed`). 21 more encode them as bool fields.
- 38 Rust fields encode a lifecycle as a `bool` (`done`, `closed`, `finished`,
  `published`, `alive`, ...). The asyncio `Future` holds `done` and
  `cancelled` as two bools. CPython's `Lib/asyncio/futures.py` keeps one
  `_state` (`PENDING`, `CANCELLED`, `FINISHED`), so two bools can represent a
  fourth, invalid state.

Rule: every lifecycle is one closed enum with exhaustive transitions. A
lifecycle that several crates or both languages read is generated from one
table, as op kinds are. A record names its state with that enum, never with a
free string. A Python-visible lifecycle maps its states onto CPython's
(previous section). The migration takes the census in order of defect risk:
runtime semantics first (asyncio futures and tasks, file and socket close,
regex iteration), then build and landing custody (artifacts, hot state,
daemons, lanes, farm runs), then reports.

## Formalization

A semantics-bearing transformation states its preconditions as checked facts
and proves itself against the formal model, not by example alone.

- Semantics: the Lean model under `formal/lean`.
- Passes: no checker yet proves a rewrite against that model. Differential
  execution (`tests/molt_diff.py`) checks observable behavior of the programs
  it runs; a bounded per-pass validator is open work (HF-800).
- Scope: the verified subset
  (`docs/spec/areas/compat/contracts/verified_subset_contract.md`) bounds what
  the model must cover.
- Search (planned, HF-95): differential fuzzing against CPython derives programs
  from the subset and reduces each failure to a typed finding test.

Prior art: CompCert's verified compiler passes, Alive2's translation validation
for LLVM, CakeML, seL4, and Csmith and YARPGen for differential fuzzing.

### Self-checking proofs (owner direction, 2026-11-30, HF-1029)

Owner direction: "make every proof self checking." A proof is a fact a pass
records on an op so that a later pass or codegen may remove work: a check, a
guard, a refcount or a call. On 2026-11-30, one slice shipped two unsound
closed-field proofs. Differential tests found both, three calls after the
fact and with no name.

Two checkers cover every proof kind:

1. **Static checker (HF-204).** An independent checker in the IR verifier
   derives the fact again, wherever the fact is local to a function (`bce_safe`
   position, guard-free rewrite rules). The producer is never its own checker.
2. **Runtime witness.** In the checked build profile, a late-TIR expansion
   inserts, beside each op that carries a proof, the op's witness: a cheap
   assertion of exactly what the proof claims. One `molt_codegen_abi`
   generator per witness gives every backend the same check. A failed witness
   aborts with the proof kind, the op's source site and the producing pass, so
   an unsound fact fails at its own site. The checked profile runs the full
   differential corpus, the CPython regression modules and the application set.

Proof kinds today, with their witnesses:

| Proof | Claim | Witness |
| --- | --- | --- |
| `nothrow_proof` | The op cannot raise | No exception pending after the op |
| `callback_free_proof` | The op runs no Python code | The thread's Python-entry count does not change across the op |
| `exact_result_proof`, `exact_result_range` | The result's exact type or range | The result's type tag, class word or range |
| `inline_int_proof` | The result fits int47 | The result fits |
| `i64_exact_proof` | The machine op cannot wrap | The overflow flag is clear |
| `closed_field_proof` | The field read cannot miss | Not the missing word, and the receiver has no instance dictionary |
| `release_unobservable` | Releasing the instance runs no finalizer | The class has no finalizer and the instance has no weak reference |
| `bce_safe` | The index is in bounds | A bounds check before the unchecked access |
| `stable_instance_class` | The instance's class never changes | The class word matches the allocation's class at each use |

Typed identity: the kinds are one closed `ProofKind` enum generated from the
`[[proof]]` and `[[proof_witness]]` rows of `runtime/molt-ir/src/tir/op_kinds.toml`
(slice 1a, 5d6b5f027f), which name each kind's attribute, claim and witness.
Producers, consumers and the static checker join the table with the reliance
edges of slice 1c. Generation refuses a kind with no witness. The spelled attribute keys (`"bce_safe"` and the `*_PROOF_ATTR`
strings) retire with the migration. A new pass that records a fact cannot
compile until the fact has a witness.

Prior art: proof-carrying code (Necula); Alive2 and CompCert translation
validation; TScert's producer/checker split; sanitizer builds (ASan, UBSan),
which check at runtime what the optimizer assumed.

As built, slice 1b (2026-12-06): `MOLT_PROOF_WITNESSES=1` selects the checked
build. Its value is part of the backend's semantic identity, so checked and
unchecked builds never share cached code. The final-TIR walker
(`codegen_ssa/proof_witness.rs`) places the witnesses, not a TIR pass. Final
TIR lowers only through that walker (Cranelift, LLVM native and LLVM wasm32),
so the checked build compiles exactly the TIR the unchecked build compiles, and
no pass can move or delete a check. The flag adds witness code only and gates
no lowering decision. An op the walker fuses with its block's packed branch is
witnessed on the hit edge. A failed witness leaves through one cold call to
`molt_proof_witness_failed`, which prints the proof attribute, its claim, the
function and the op's ordinal, then aborts. The producing pass joins that
message once `mark_proof` carries a typed pass identity.

Coverage is a column of the `[[proof_witness]]` table in `op_kinds.toml`
(`checked`, `partial` or `pending`, with a note naming what is not tested or
what the check needs). Generation refuses a witness that serves no proof, and a
walker test holds the checked and partial rows equal to the witnesses it emits.
Checked in slice 1b: `no_pending_exception` (clear before the op implies clear
after it) and `result_fits_inline_int`; partial: `result_in_range` and
`result_type_matches`.

A heap proof is relied on where it is consumed, not where a pass records it.
`release_unobservable` sits on the allocation, while `DecRef`, frame-home
placement, fresh stores and partial escape rely on it; `stable_instance_class`
feeds callee parameters, callee selection and exact-receiver rewrites, none of
which carries the attribute. A witness at the producer would check the wrong
point. Slice 1c therefore adds typed reliance edges (each relying op names the
proof it relies on, and its witness runs there) and one thread-record counter
of Python entries; compared across an op, the counter checks
`callback_free_proof`, and through the relying `DecRef`, `release_unobservable`.

As built, slice 1c-1 (2026-12-06): the counter is the thread-record word at
`THREAD_RECORD_PYTHON_ENTRY_COUNT_OFFSET` (128; the virtual exception depth
moved to 136, generated-object ABI revision 21). The runtime never bumps it.
In the checked build, every compiled function prologue adds one
(`lower_function`, `count_python_entry`). Molt has no interpreter, so every
executed Python body enters a compiled prologue: finalizers, weakref callbacks,
dunders the runtime dispatches, generator resumes and C-API callbacks included.
Inlined bodies run no prologue, but they are visible ops in the caller, not
hidden behind the proven op. Helper bodies (release and field-release helpers)
and trampolines are not Python bodies and never count; the Python they run
enters its own prologue. The `CallbackFree` witness reads the count before the
op and after it, raised or completed, and aborts if it changed. Unchecked
builds emit no count and no read. The one semantic reader of the proof
(`op_instance_effects_for_op`) clears only `may_call_python`, so "no Python
entry across the op" is exactly the claim it relies on.

### Checking the shared NaN-box instruction generators

The formal CI command `formal.lean.boxed-words` runs the production
[`boxed_word` generators](../../../runtime/molt-codegen-abi/src/boxed_word.rs)
with a Rust implementation of their existing `WordBuilder` interface. It
renders the emitted operations as Lean bitvector terms. A separately
maintained [contract](../../../formal/lean/MoltTIR/Runtime/BoxedWordContract.lean)
requires tag tests and their complements for each of the five tags, signed
inline integer packing, unpacking and admission, boolean payload extraction,
and floating-point classification. Each obligation quantifies over all
64-bit inputs. The admission theorem has the type `Refines production` for
the compiled producer in that run.

The proof runner builds a fresh generated Lean module. A change to Rust
operand order, constants, comparisons or shifts therefore changes the term
Lean checks. Missing operations fail elaboration. The admission check audits
transitive assumptions and replays any native bitvector certificate with the
pinned Lean checker. Lean's compiled certificate evaluator and the mapping
from `WordBuilder` primitives to bitvectors are part of this check's trusted
base. [Lean bitvector verification](https://lean-lang.org/doc/reference/latest/Basic-Types/Bitvectors/)

This gate covers the shared generator layer. Refinement of individual native,
LLVM and Wasm instruction spellings, proofs that callers satisfy boxing
preconditions, and runtime witness insertion for the other HF-1029 facts
remain open. The formal job runs once per selected change. Reusing that
compiler for a guest introduces no Lean process in the guest build.

## How a design applies this

Before code, a design names: the closed types it adds or extends and their
source; each lifecycle it touches, as a state table with its transitions and
lock; and the precondition or semantic property each transformation must keep,
with the check that proves it. Prior art per findings family is in
[findings_prior_art.md](../findings_prior_art.md).

A Python-visible lifecycle maps its states onto CPython's, cited by file and
symbol: frames, `Include/internal/pycore_frame.h` `_framestate`; generators,
coroutines and async generators, `Lib/inspect.py` `getgeneratorstate` and its
siblings; module import, `Lib/importlib/_bootstrap.py` `spec._initializing`;
finalization (PEP 442), `Include/internal/pycore_gc.h` `_PyGC_FINALIZED`.
Molt's layouts may differ; differential tests check the observable states
against CPython.

## TIR operation representation (HF-1068, 2026-12-07)

Status 2026-12-13: reviewed design from 2026-12-07, not yet implemented on
main. `df829eccb3` (2026-12-10) since removed the string-keyed attribute
maps, so the attribute measurements describe the IR before that change.
The op shape, the generated `OpData` and the slice order still stand.
HF-1068 records the unlanded `OpData` and fold-table experiments.

Status: direction accepted 2026-12-07; amended for the coordinator's eight
points and the Goldfish review. G1 (literal payloads) is the first client.

### Baseline at fd047f04d3

Base `fd047f04d3` (Codex G2-G5), macOS arm64, sizes from `size_of`. Op counts
cover the whole `sqlglot_pipeline` closure: an in-process LLVM dev build
(`MOLT_BACKEND_DAEMON=0`, cold cache) with `MOLT_TIR_DUMP=1`. The earlier
108-function sample was a truncated relay (HF-1066); both relay paths now
say what they drop or forward it whole.

| Fact | Value |
|---|---|
| `TirOp` inline | 160 B: `AttrDict` 32, two `Vec` 48, three boxes 24, `Option<TirNameId>` 16 (`Arc<str>`), `OpPayload` 8, ids and span |
| Heap | one hashbrown table per op with attributes; a heap `String` per key |
| Functions, ops | 10,017 functions, 1,915,659 ops; per function median 59, mean 191.2, max 13,466 |
| Op storage | 1,915,659 x 160 B = 306 MB inline at baseline; 61 MB at 32 B |
| Constant ops | 252,059 (13.2%) |
| Ops with no attribute | 555,952 (29%) |
| Commonest keys | `_source_op_idx` 1,174,647; `_source_line` 1,018,052; `_end_col_offset` 1,016,217; `_col_offset` 746,317; `_simple_out` 655,385; `value` 616,140; `s_value` 266,386; `nothrow_proof` 83,470; `_var` 80,123 |
| Distinct keys | about 50, plus `_simple_result_0` to `_simple_result_73` |

The four G1 keys do not each name one meaning:
- `value` is a literal on 100,039 of 616,140 uses (16%: `const_int`
  81,886, `const_bool` 18,153). The rest are immediates: `check_exception`
  267,568, `frame_set_location` 139,853, `line` 41,241, `frame_home_store`
  27,198, `trace_enter_slot` 10,619, `func_new` 10,149.
- `s_value` is a literal on 80,464 of 266,386 uses (30%, `const_str`). The
  rest are names and symbols: `call` 94,165, `load_attr` 19,649,
  `load_method` 13,005, `code_slot_set` 12,292, `trace_enter_slot` 10,800,
  `function_init_compiled` 10,621, `module_slot` 8,240.
- `f_value` (29) and `bytes` (16,113) are always literals.

### Block storage and the function archive (HF-981, 2026-12-27)

The current implementation changes two costs around the op. The in-memory
`TirOp` still owns its existing payload and operand lists. The 32-byte
stride below remains a design target.

`TirFunction` owns a contiguous row per live block. Ordinal keys are
implicit, so an already ordered SSA vector can become the function body
without moving any blocks. Deletion swaps the last row into the gap.
An out-of-order insertion or a gap can materialize one ordered index of
live keys. Lookup then maps the stable `BlockId` to its physical row.
The index uses the workspace's [IndexSet](https://docs.rs/indexmap/latest/indexmap/set/struct.IndexSet.html)
(MIT or Apache-2.0). A maximum input id must never set a capacity.
The verifier compares storage keys to payload ids independently even
when a mutable caller damages the payload. Traversal order is physical.
Numbering passes take a sorted id snapshot before assigning new ids.
Printing and serialization borrow ordered rows directly in ordinal bodies.

Of 268 functions observed on a native build, 265 had ordinal block keys.
15,900 of 15,903 keys matched their sorted offsets. In a separate replay
of these id sequences repeated 32 times with empty blocks on macOS arm64,
median construction took 5.26 ms (previously 14.52), eight scans 6.03 ms
(previously 25.31), and indexed reads 12.98 ms (previously 33.30).
Peak resident memory in that replay fell from 145 to 74 MiB. Payload
costs in a running optimizer will dilute these isolated savings.

The v50 binary function record streams block and op references from the
function. A [MessagePack](https://github.com/msgpack/msgpack/blob/master/spec.md)
array stores an unsigned field mask followed by dialect, opcode, operands,
results and the selected fields in increasing bit order. The reader and
both writers use one bit assignment. The reader rejects unknown bits,
noncanonical defaults, extra elements, truncation and numeric identity
ordinals. Relocation, verification and named JSON still use the same typed
artifact. The new version invalidates old binary records. Repeating the
default fields or naming every present field would keep more bytes on
every cache read and digest.

The same 268 functions contained 36,634 ops. Comparing complete decoded
records, including relocation slots, preserved the multiset of bodies. Encoded bytes
fell from 6,815,928 to 3,718,846. The 45.4% reduction applies to these
function records only. Objects, linked executables and caches containing
other entries have different denominators.

### The op

One op is 32 B with no per-op heap:

```rust
struct OpNode {
    data: OpData,        // 16 B: the tag is the opcode; payload <= 12 B, align 4
    args: ValueList,     // 4 B: handle into the function's value-list pool
    results: ValueList,  // 4 B
    site: SiteId,        // 4 B: row in the function's source-site table
    proofs: ProofSet,    // 4 B: one bit per opcode-independent ProofKind (19 today)
}
```

**One discriminant.** `OpData` is generated from `op_kinds.toml` with one
variant per opcode; operand-only opcodes are unit variants. `opcode()` is a
generated match on the tag, so the opcode and its data cannot disagree and no
verifier rule polices them. `OpCode` stays as the fieldless projection that
tables and matches use. Fields are private; ops are made only by the
generated builders. Payload words are `u32`-aligned (`i64` and `f64` bits as
`[u32; 2]`, as Zig's `extra` does), so a 12 B payload plus a 2 B tag is 16 B.
Values that do not fit go to a pool or a side table.

**Stable op identity.** Ops live in a per-function `PrimaryMap<OpId, OpNode>`;
each block holds its order as a list of `OpId`, as Cranelift separates
`DataFlowGraph` from `Layout`. An `OpId` is never reused within a function, so
insertion and removal keep it. Side tables are `SecondaryMap<OpId, T>` when
dense and a sorted `(OpId, T)` vector when sparse. `OpId` replaces
`_source_op_idx` (6,136 uses, the commonest key) wherever a pass pairs ops;
its SimpleIR-index use dies with SimpleIR.

Prior art, read 2026-12-07 for ideas only: Cranelift `InstructionData` (16 B,
size checked by a test; `EntityList`/`ListPool`; `Constant` handles;
[instructions.rs](https://github.com/bytecodealliance/wasmtime/blob/main/cranelift/codegen/src/ir/instructions.rs),
Apache-2.0 WITH LLVM-exception); Zig AIR (`Inst { tag: u8, data: 8 B }`,
struct-of-arrays, `u32` `extra`, one `Ref` for instructions and InternPool
values; [Air.zig](https://github.com/ziglang/zig/blob/master/src/Air.zig),
MIT); MLIR ODS (accessors, verifier, printer and parser from one definition;
uniqued attributes; Apache-2.0 WITH LLVM-exception); rustc `newtype_index!`
and `IndexVec` (MIT/Apache-2.0). The array-of-structs enum and Zig's
struct-of-arrays are both 5 times smaller inline than today, and more once
the per-op table goes. The gap between them is unmeasured and small beside
that, so the simple enum wins now.
Accessors keep struct-of-arrays open.

### Where each fact goes

The rule: a fact is inline when every op of its opcode carries it and it
fits 12 B; an opcode-independent yes/no fact is a `ProofSet` bit; anything
sparse or larger is a side table keyed by `OpId`. "Owner" is who moves it.

| Today | Destination | Owner |
|---|---|---|
| `opcode`, `payload: OpPayload` | the `OpData` tag and variant | G1 slice 1 |
| `dialect` | derived from the opcode; field deleted. `Gpu`, `Par` and `Simd` had no producer and are deleted; a future dialect returns as a generated schema row, so nothing is precluded | G1 slice 1 |
| `operands`, `results` (`Vec`; 1,772 uses in molt-passes) | `ValueList` handles into the function's pool | G1 slice 6 |
| `value`, `f_value` on `ConstInt/Bool/Float` | inline scalar: `ConstInt(i64)`, `ConstFloat(F64Bits)`, `ConstBool(bool)`; done | G1 slice 1 |
| `s_value`, `bytes` on `ConstStr/Bytes/BigInt` | `ConstId` into the module `ConstPool` | G1 slice 2 |
| `value` on `check_exception`, `frame_set_location`, `frame_home_*`, `line`, `trace_enter_slot`, `func_new` | inline in that variant | G1 slice 3 |
| `exception_frame` (Codex G4) | `check_exception` variant inline: edge `u8`, location `u32`, poll and checked-invocation bits; `exception_source` on other ops: side table | Codex |
| `s_value` names on calls, methods, attributes, code slots; `name` (Codex G2) | `TirNameId` inline | G1 slice 4, using the existing interner |
| `_source_line`, `_col_offset`, `_end_col_offset`, `_source_file`, `source_span` | the `SourceSite` row behind `site` | G1 slice 5 |
| `_source_op_idx` | `OpId` (pairing); dies with SimpleIR (index) | G1 slice 5 |
| `origin: Option<OpKind>` (wire kind) | renamed `wire_kind`; inline on the `Copy` family; dies with SimpleIR | Codex (SimpleIR residue) |
| `runtime: Option<RuntimeFn>` | inline in `CallRuntime` | Codex (every other key) |
| `callee: Option<FunctionId>` | inline in function-reference variants | Codex |
| `routing` (Codex G5) | inline when <= 12 B (`container_type`, `builtin_name`, `runtime_symbol`); `class_definition`, `native_callable_*`: side table | Codex |
| `definition_facts` (Codex G3) | side table; `exact_field_slots: Vec<(String, i64)>` becomes typed slot ids first | Codex |
| `ProofKind` keys (`nothrow_proof`, `inline_int_proof`, `callback_free_proof`, `exact_result_proof`, ...) | `ProofSet` bits | Codex |
| `exact_result_range` (`IntRange`, 16 B), `argument_custody` (bytes per operand) | side tables | Codex |
| `_simple_out`, `_var`, `_simple_result_*`, `_simple_var_operand`, `_type_hint`, G6 flags, `fast_math`, all other keys | inline, `ProofSet` or side table by the rule; SimpleIR residue dies with SimpleIR | Codex |

The block accessors now isolate the [dense and remapped layouts](#block-storage-and-the-function-archive-hf-981-2026-12-27).
The historical attribute counts above predate the removal of `AttrDict` in
`df829eccb3`. Changing block storage has no bearing on the remaining
operation payload work.

### Op size by slice

| After | Inline op | Per-op heap |
|---|---|---|
| today | 160 B | map buckets and keys on ops with attributes |
| slice 1 | 160 B measured: `OpData` (16 B with the `ConstInt(i64)` payload) replaces `opcode`, `payload` and `dialect`; slice 1 alone measured 152 B before the scalar payloads | none on scalar constants |
| slices 2-5 | 152 B after slice 4 (148 B padded to 8): `TirNameId` inline (4 B) replaces `Option<TirNameId>` (16 B, `Arc<str>`); the map empties family by family | none on migrated families |
| Codex's keys gone, `AttrDict` deleted | minus 32 B (the map) and 24 B (three boxes) | none |
| slice 6 (`ValueList`) | minus 40 B (two `Vec` to two handles) | none |
| boxes, spans and ids folded | 32 B | none |

### Stable identity (HF-1070)

`OpId`, `ValueId`, `BlockId`, `ConstId`, `TirNameId` and `SiteId` are dense
local identities. A module can use a different numbering for the same
contents. The goal is to serialize each function by content and remap
references at the destination. `TirNameId` already indexes the module's
spelling table with a four-byte `NonZeroU32`. Names cross the artifact
boundary by content.

An ordered spelling table defines the meaning of every index. Its lookup
index is derived. `TirNameInterner` therefore implements `Eq`, letting
`Arc` compare shared tables by identity. A hit retains the shared table.
Inlining and generator fusion can keep the longer of two prefix-compatible
tables without rewriting any ID. Reordered names require relocation, even
when the two tables contain exactly the same set.

On the 20,182-body SQLGlot image, the median of three comparisons of all
body table handles with the shared module handle fell from 6.17 s to
13.2 µs (arm64, Rust 1.100, dev-fast libraries). Comparing every lowered
function against its clone once took 6.57 s before and 111 ms after,
excluding cloning. All 20,182 compared equal. These are isolated equality
costs. The probes read the same addressed image, ran native preparation
and lowering, and merged the module names before timing.

The v50 writer still records the function's own block and value ids. Its
canonical ordering removes dependence on insertion order. Two otherwise
equal bodies with different local numbering can still have different bytes.
Dropping id columns requires a complete remap of blocks, definitions,
operands, terminators and side tables, including sparse bodies. The position
of a live block in memory can change on deletion.

### Phases as types

`TirFunction<P>` carries a zero-sized phase marker. Passes take the phase-free
body `&mut TirBody`, so a pass cannot change phase.

| Transition | Owner |
|---|---|
| SSA lift -> `Lifted` | the lift |
| `Lifted` -> `Verified` | `verify`, the only constructor |
| `Verified` -> `Optimized` | the pass manager, which already re-verifies after the pipeline (`pass_manager.rs`) |
| `Optimized` -> `Prepared` | backend preparation |
| cache bytes -> `Optimized` | the loader, through the same verifying constructor |

**Verifier cost**, measured in the same build: 26,201 verifier runs over
4.22 M ops took 1.22 s CPU, 288 ns per op (median 17 us per function, max
6.9 ms), against 438 s CPU in the passes: 0.28%. After the pipeline it is
negligible. On a cache load it is not, because no pass runs: re-verifying the
whole closure's 1.9 M ops costs about 0.55 s CPU per edit rebuild. The loader
re-verifies every function today (`deserialize_tir_function`).

So a cached function carries a `Verified` witness instead.
- The cache writes only functions that passed the verifier.
- Its namespace is the backend binary's identity (`backend_cache_namespace`),
  so only the same verifier reads them.
- Its key is the content hash.
- Its envelope carries a SHA-256 of the payload, checked on read.

The loader then builds `Optimized` through a constructor private to the cache.
It still checks the program-dependent bindings it checks today (callee
symbols). Debug builds re-verify. Besides content, only a new backend binary
invalidates the witness, and the verifier's version is part of that binary's
identity.

### Generated from one row

Each `op_kinds.toml` opcode row gains a typed `data` schema (`i64`, `f64`,
`bool`, `ConstId`, `TirNameId` and existing typed ids). I extend
`tools/gen_op_kinds.py` and its `tools/op_kinds` package, the one generator
of that authority; a second generator for the same table would split it. The
Python projects rows only (about 600 lines); the emitted Rust carries the
logic: the `OpData` variant, builders, accessors, printer and parser.

### Text tests once

The parser reads a whole function only when every op in it is typed; an op
that still needs an attribute is a typed parse refusal, never a parsed map.
Slice 1b adds the structural parser (blocks, values, terminators) beside the
generated per-variant parsers. From then, a test whose ops are all migrated
moves to text once. A test that still needs an unmigrated attribute keeps its
builder form; only its helper bodies change (one edit per helper, call sites
untouched), and it moves to text in the slice that removes its last attribute.

### One definition of each op's meaning

Effects come only from the schema row (generated `OpcodeEffects`), refined by
the op's `ProofSet`. `op_semantics.rs` holds value semantics only; its effect
queries (`op_instance_effects_for_op`, `terminator_effects`) move beside the
generated effect tables. Its domain is `ConstValue`: `Int(i64)`,
`Float(f64 bits)`, `Bool`, `None`, and `Str`, `Bytes`, `BigInt`, `Tuple` as
`ConstId`s, immutable Python values with no object identity. One function,
`fold(&OpData, &[ConstValue], &ConstPool) -> Fold { Value | Raises(kind) |
Unknown }`, has two callers on its first day, in slice 1: SCCP's evaluator
(`sccp/eval/ops.rs`, whose private `ConstVal` holds `Str(String)`) and
value-range's integer fold (`value_range/lengths.rs`, a second copy of the same
arithmetic). Folding keeps an op whose result is `Raises`.

Slice 1a built the first form: `fold(OpData, &[Option<&ConstValue>]) ->
Option<ConstValue>` in `op_semantics/fold.rs`, with `Str(String)` and
`Tuple(Arc<[ConstValue]>)` still owned in the value, and `None` for both
`Raises` and `Unknown`. Slice 2 moves `Str`, `Bytes`, `BigInt` and `Tuple` to
`ConstId`s and adds the `&ConstPool` parameter. `Fold::Raises(kind)` arrives
with its first reader, the reference interpreter; no caller tells it apart from
`Unknown` today. The reference
interpreter is a later caller; its values are `Const(ConstValue)` or an
object, and it calls `fold` when every operand is a constant and a runtime
entry by `RuntimeFn` id otherwise.

### Origin preservation

`site` is required on every op. The row is
`SourceSite { file: FileId, line, col, end_col, span, inlined_at: Option<SiteId> }`.

- **Insert rule.** Builders take a `SiteId` argument with no default. An
  inserted op (a reference-count op, a guard) takes the site of the op it
  serves: the use whose value it releases, or the op it guards. Function entry
  and exit ops take row 0, the function's definition.
- **Inline rule.** The inliner appends the callee's rows to the caller's table
  with `inlined_at` set to the call op's site, then remaps the callee's ids.
- **Verifier rule.** Every `site` indexes the table, and every `inlined_at`
  names an earlier row, so chains end. Cost: 4 B per op and one bounds check
  per op and row at verification.

### Version-free middle (HF-1088)

TIR, passes and backends never see a target version. A difference in meaning
becomes a different op or a typed operand, chosen once at lowering; the
frontend's one typed feature question lives with the required-versions fact in
`src/molt/target_python_policy.py`, and no code compares a version number.
Baseline: molt-passes, molt-tir and molt-backend-native have 0 version
branches (6 comment matches); the front half has 46 sites (molt-backend 43 in
source scans and initializers, molt-ir 3 in lowering-model refusal text). The
246 raw lines under `runtime/` include the guest runtime, which implements
per-version behaviour by design. Python 3.15 is the only required target.

Errors become one typed diagnostic with stable codes, never
`Result<_, String>`; that is its own design. The page bakes in no object
layout: `ConstPool` holds Python values as bytes, and headers, reference
counts and image-heap materialization belong to slot-06's layout contract
(HF-1071).

### Migration slices

Each slice moves one family's producer, every reader and the tests together,
then the verifier and cache loader reject that family's keys. No slice keeps a
key reader beside the typed field.

1. Generator, `OpData` with the opcode as its tag, scalar constants, `fold`
   with its two callers, `dialect` derived.
1a. One `Primitive` per scalar row replaces SCCP's `SccpConstantEvalRule` and
    value-range's `ValueRangeConstFoldRule` (two closed enums for one fact);
    `fold` interprets it. A family whose meaning fits no `Primitive` keeps a
    Rust function, and its row says so. The SMT-LIB or Lean exporter is not
    built now.
1b. Structural text parser; first text tests.
1c. Foundation crate below `molt-ir` and `molt-discovery`: `PrimaryMap` and
    `SecondaryMap` over dense ids, a dense bitset, a generic `Interner<Tag>`
    (Codex's `TirNameInterner` design: `NonZeroU32` niche, id-only hash table,
    content serialization) and generated well-known names. Keep traversal
    order explicit when lifting the current block store into shared storage.
    Disjoint borrows should remove whole-op clones. The remaining work
    includes canonical id remapping (see Stable identity) and consolidating
    the reverse-postorder functions in `traversal.rs`. Later passes move their `ValueId` and
    `BlockId` maps (883 in `molt-passes`, 69 in `molt-ir`) as they are
    touched.
1e. Memory effects: `{read, write} x {local, shared}` replaces
    `may_access_arbitrary_heap` in the row (9 Rust reader sites, 15 generator
    sites, 31 explicit rows, 15 test sites); each explicit row is decided
    from what the op reads and writes.
2. Owned literals into `ConstPool`. `ConstValue`, `ConstPool`, `Primitive`
   and `fold` live in the 1c foundation crate, so discovery's static truth
   and the Rust front half fold through the same code as SCCP and value
   range; six copies of constant meaning become one. `molt-ir` keeps only the
   generated opcode-to-`Primitive` table.
3. Exception and frame immediates.
4. Move remaining name payloads to the module's existing `TirNameId` interner.
5. `SiteId` and the site table; `OpId` replaces `_source_op_idx`.
6. `ValueList` operands and results (G1).
7. The remaining dense-id maps in hot passes move to `SecondaryMap`.

Each slice report gives spelled sites before and after by key, op size before
and after, and Rust lines added and removed.

### Regret check

1. **Seam rows.** Closes HF-1068 and HF-1069. Advances HF-1070 (content
   serialization, in-memory ids never persisted) and HF-1073 (side tables keyed
   by `OpId` are pass fact contracts). Leaves HF-1071 and HF-1072 alone.
2. **Swap points.** Readers use only accessors and builders, so storage
   (enum or struct-of-arrays) can change without pass edits once the 5,494
   `.blocks` uses and the 1,772 list uses are behind them. A pass with declared
   fact inputs and outputs can move (HF-1073). A backend implements one
   lowering trait over `TirFunction<Prepared>`.
3. **Hard to change in two years.** The schema becomes the one op definition,
   so a new way to describe ops is a generator change; acceptable, it is the
   closed-world source of truth already. `ConstPool` is per module, so a
   whole-program pool needs a link-time remap; acceptable, the loader and
   inliner already remap.
4. **Does not preclude.** Nothing here is built now.

| Technique | Status under this design |
|---|---|
| Equality saturation (egg, MIT; egglog) | Allowed: `OpData` is `Copy + Eq + Hash` over interned ids, so an e-node is `(OpData, [EClassId])`. Rewrite rules must stay schema rows (as `CanonicalizeBinaryRule` is today), not Rust code. |
| Translation validation, machine-checked passes (Alive2, MIT; CompCert) | Unblocked by slice 1a: each scalar row names a closed `Primitive` that `fold` interprets; an exporter can emit SMT-LIB or Lean from the same rows later. |
| Profile-fed or learned inlining and specialization | Allowed: ids are not stable across builds, but a site's content (file, line, columns, `inlined_at` chain) is. Its hash is the profile key, and profile data is a side table keyed by `OpId`, filled at load. |
| A second middle shape (sea-of-nodes, regions) | Allowed: the op map is separate from block order, so ops can float, provided passes use accessors only. |
| WASM GC, typed references, tagged-memory hardware | Allowed: the op names no word layout or pointer width, and `ConstPool` holds bytes. NaN-boxing stays in lowering and the layout contract (HF-1071). |
| Free-threading by default | Unblocked by slice 1e: the row's typed memory-effect set {read, write} x {local, shared} replaces `may_access_arbitrary_heap`. |
