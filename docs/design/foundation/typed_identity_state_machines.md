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
| Findings | ledger, `tests/findings/finding_ids.py` | `OpenFindingId`, `FixedFindingId` landed |
| Capability tiers | `runtime/host_capabilities.toml` | generated tier table landed |
| Environment variables | `src/molt/environment_registry.toml` | registry landed |
| Storage classes | storage authority | planned (HF-582) |
| Optimization gates | gate names its owning `OpenFindingId` | proposed (family P) |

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
