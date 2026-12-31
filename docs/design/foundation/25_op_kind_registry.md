<!-- Design doc (task #57). Rust and Python identity contracts updated for steps 4a/4b, 2026-10-29. Historical audit observations are explicitly labeled below. -->

# Op-Kind Single-Source-of-Truth Registry

> 2026-11-21 status: the Luau and Rust-source targets and the direct WASM backend named in this
> design are deleted; the MLIR backend followed on 2026-12-06 (HF-830). Shipped backends are Cranelift and LLVM; WASM builds through LLVM wasm32.
> Current authorities: `docs/design/foundation/call_anatomy.md` and `78_whole_program_type_flow.md`.


**Status:** The registry generates the closed Rust wire type, Python `FrontendOpKind`/`WireOpKind` Literal types, and their typed facts. Step 4b is implemented on `lane/opkind-step4b-python`; local qualification and integration are distinct. The producer census remains in `tools/op_kinds/census.py`; `tools/audit_op_kinds.py` retains normalized runtime ABI checks. Python membership source scrapers are retired in favor of `ty`. Current V1 qualification and burndown belong to [the V1 ledger](../../agent/V1_HANDOFF_FINDINGS.md).

**Bug class killed:** cross-component op-"kind"-string drift — molt's most prolific silent-miscompile family (5 proven instances; see "Motivation").

The gap counts and async-op examples in §4 below are a June 2026 audit snapshot,
not the current operation inventory. Source calls now dispatch through live
callable bindings: the obsolete spelling-specialized channel, spawn,
cancellation, future/promise, and thread-submit SimpleIR lanes (including
channel-specific yield opcodes) were retired. `block_on` and `call_async`
remain live state-machine operations; runtime intrinsic providers remain
separate from retired compiler operation spellings.

---

## Producer census and typed op kinds (HF-197)

**Defect class.** A registered kind can lose its last producer while every
consumer still compiles. Consumers match kinds as strings, and registration
comes from membership in fact tables, so nothing notices. 60ba99b54 removed the
name-matched producers of `JSON_PARSE`, `MSGPACK_PARSE`, `CBOR_PARSE` and
`BUFFER2D_*` (correctly: they ignored rebinding) and left the serializer arms,
four backends' lowering arms, WASM manifest rows and tests behind. Fifty-four
frontend kinds were in that state on 2026-10-14.

**Frontend census (live).** `tools/op_kinds/census.py` proves the set of
`MoltOp` kinds that production frontend code can build, and the set of kinds
that frontend code tests for. Every kind expression at a `MoltOp(...)` site must
resolve to a finite set of literals: a literal or conditional over literals;
`<op>.kind` (a re-emit, which builds nothing new); a name whose every binding
resolves; a parameter, over every direct call or `partial` of its function; a
subscript or `.get` of a literal dict, a module or class constant, a dict
comprehension or a generated `*_OP_KIND` table; or a call whose every `return`
resolves. Anything else is unresolved, and the check names the site and the
reason. Kinds are therefore spelled out, never computed: f-strings, `+=` and
`.upper()` on kind names are rejected. `tests/test_frontend_op_kind_registry.py`
requires that every kind expression resolves and that no registered kind is
referenced anywhere in the compiler's
Python (`src/molt/frontend`, `src/molt/debug`, `tools/op_kinds`) unless it is
produced: a comparison, set member, table key, generated named constant or
registry override for a dead kind fails the check. `ty` independently checks
producer membership through `MoltOp.kind: FrontendOpKind`.

**Deleting a consumer is not deleting an optimization.** A consumer of a kind
nothing produces is dead code and removing it changes no behaviour. The
performance went away when the producer did. Recover it through the general
mechanisms, never by reviving name-matched lowering: inline thin wrappers whose
binding is proven, lower calls through proven intrinsic globals directly,
guarded builtins (HF-79) and the general counted loop (HF-185). Measure each
lost family against the current path and CPython before its backend lowering is
retired, and record the numbers in HF-197.

**Order.**
1. Frontend census and deletion of frontend consumers (done: 54 kinds, IR
   byte-identical on 1,894 programs; the 42 wire kinds they hid are now in the
   audit's `mapped_never_emitted` baseline).
2. Wire census: serializer output of produced frontend kinds, CLI-prepared IR
   and Rust producers (`lower_to_simple`, passes, backend rewrites). Classify
   each wire-dead kind's backend lowering as a plain runtime call (retire it;
   recover the speed through a general mechanism) or specialized codegen
   (keep it, reached from a proven or guarded binding fact).
3. Explicit per-kind registry rows with producer, alias, private and custody
   columns; registration stops being implied by fact-table membership.
4. A generated `OpKind` enum for `OpIR.kind` and the TIR specialization carrier
   (`_original_kind`), parsed once at the wire; serde uses wire names, never
   discriminants; per-kind facts become generated methods.
5. Retire the source scrapers in `tools/audit_op_kinds.py` that rustc then
   enforces. The census stays: no type system proves that a variant is built.

**Step 4 runs next, before steps 2 and 3 (decided 2026-10-29).** Steps 2 and 3
hunt dead kinds by reading source, which is the method that failed in HF-197.
Once the kind is a closed type, rustc names every consumer of a variant, so the
wire census and the dead-kind deletions of steps 2 and 3 become variant
deletions that the compiler checks. Step 1 already landed; the census tool stays.

Baseline on 12b1a8e3a1: `OpIR.kind` is a `String` (`runtime/molt-ir/src/ir.rs`,
`#[derive(Deserialize, Default)]`, `deny_unknown_fields`); 536 wire kinds are
registered; the generator emits 36 `simpleir_kind_is_*(kind: &str) -> bool`
predicates, which name the strings in one place but do not type them; about
1,120 Rust sites compare kind strings (molt-passes 263, molt-tir 258,
molt-backend-native 210, molt-backend-luau 120, molt-ir 115, the deleted hand-written WASM code generator crate
102, molt-backend-rust 23, molt-backend 21, molt-backend-mlir 3); TIR carries
the source spelling in a `_original_kind` string attribute (496 references);
Python builds `MoltOp(kind=...)` with `kind: str` (`src/molt/frontend/_types.py`).

**Step 4 specification.**
- **One closed type per vocabulary.** `tools/gen_op_kinds.py` generates
  `pub enum OpKind` (wire vocabulary) from `op_kinds.toml`: one variant per
  registered wire kind, `#[repr(u16)]`, `Copy`, `Eq`, `Hash`, and
  `#[serde(rename = "<wire name>")]` on each variant. There is no `Other(String)`
  variant and no wildcard default. Backend-private kinds (Luau's 26) are
  variants with a generated owner fact, not a second string list.
- **Parse once, at the wire.** Decoding an unknown spelling is a
  deserialization error that names the spelling and the input; nothing past the
  decoder sees a string kind. `OpIR` loses its derived `Default`; constructions
  name their kind (`OpIR::new(OpKind::Add)` plus struct update).
- **Facts are exhaustive methods.** Each `simpleir_kind_is_*` predicate becomes
  a generated `const fn` on `OpKind` whose `match` lists every variant with no
  `_ =>` arm, so a new kind forces a decision in every fact family.
- **TIR keeps the type.** The `_original_kind` string attribute becomes a typed
  field on the TIR operation (`origin: Option<OpKind>`), and `kind_to_opcode`
  takes `OpKind`. The reverse opcode projection returns `Option<OpKind>`:
  structured TIR operations without a wire representation have no wire kind.
  Analysis preserves that absence; wire emission must diagnose it rather than
  invent a kind. The TIR cache format records the typed origin (format v4),
  and both deserialization and verification reject the retired attribute key.
- **Backends match variants.** Native (Cranelift and LLVM), WASM, the JIT, Luau,
  Rust and MLIR match `OpKind` variants. A backend's top-level lowering `match`
  has no wildcard arm: a kind it does not lower maps to a typed refusal with a
  diagnostic. This is contract parity for every backend, including the
  experimental ones; implementation parity is required only for the P0 cells.
- **Python is checked by `ty`.** The generator also emits
  `FrontendOpKind = Literal[...]` and `WireOpKind = Literal[...]`;
  `MoltOp.kind` is a `FrontendOpKind`, and the JSON mapper returns `WireOpKind`.
- **Delete what the types replace** (step 5): the `&str` predicates and the
  scraper checks in `tools/audit_op_kinds.py` that rustc and `ty` now enforce.

The Rust migration is step 4a; the Python `Literal` migration is step 4b.
Rust type closure replaces registration probes inside typed consumers; the
wire decoder still rejects unknown spellings and preserves retired-kind
diagnostics. Private-owner, shape, payload, symbol and target-support admission
remain separate obligations. The producer census remains authoritative for
proving that registrations have producers.

**Step 4b implementation (2026-10-29).** `tools/gen_op_kinds.py` projects both
Literal domains from the same registration authorities as Rust `OpKind`.
`MoltOp.kind`, producer helper parameters/returns, binary/augmented-assignment
maps, CFG projections and optimizer kind tables keep `FrontendOpKind`.
Async liveness consumes the generated frontend trailing-result projection
instead of lowercasing a frontend kind to query a wire fact.
The serializer's `SimpleIROp` TypedDict requires `kind: WireOpKind`; every
handler, scalarization/fusion rewrite and CLI-authored operation preserves that
field type. Its remaining payload fields retain their existing dynamic shapes.
JSON and MessagePack carry the same string spellings.

`frontend_wire_kind` returns `WireOpKind` through the generated
`FRONTEND_WIRE_KIND` table, including declared alternative frontend spellings.
It replaces runtime case conversion; absent direct lowering has no invented
fallback. Existing bytes, field roles, semantic lowering and admission checks
remain unchanged. No cast, ignore or open string producer replaces a typed site.

Python permits equality between unrelated strings even with a Literal-typed
operand. Generated `FrontendKinds`/`WireKinds` Final constants therefore name
scalar kind comparisons; a misspelled member fails attribute resolution in `ty`.
Membership groups and lookup keys/values are typed closed-domain tables.
Repeated membership groups are stored once at module scope, preserving the
constant-set hot path instead of building sets of named constants per operation.
These are generated/plain string constants, not a second runtime enum or registry.
The census counts named frontend constants as consumers as well as literal
references, so this migration does not hide dead registrations.

**Retired by types.** The Python emitter AST resolver in
`tools/audit_op_kinds.py` (`FrontendKinds`, `extract_frontend_kinds`, guard/name/
call-site resolution, `unregistered_frontend_wire` and `unresolved_frontend`)
and its synthetic scraper-mutation tests are removed. The frontend-produced
membership and serialized-dictionary membership source tests are removed;
closed Literal/TypedDict fields now enforce those obligations. The old empty
audit-baseline comparison test is removed. Generator synchronization, registry
versus both Literal domains/Rust enum, actual JSON/MessagePack mapping, runtime
rejection, and producer reachability remain separate tests. The generator
manifest records all three operation types as closed domains. The retained
proof-plan audit command continues to check normalized runtime ABI/export
facts, which `ty` and rustc cannot establish from spelling membership.

Step 4b does not retire the producer census, normalized ABI checks, shape and
payload validation, backend-private admission or target support checks. It does
not close wire producer census/variant retirement in steps 2 and 3. The Claude
integrator owns ledger disposition, landing and lane retirement.

Cost: decoding matches a short string against a generated table and allocates
nothing, where the `String` field allocated per operation; each `OpIR` loses a
24-byte `String` for a 2-byte tag; and kind tests become integer compares. Proof:
byte-identical SimpleIR and native binaries on the differential corpus before
and after; every backend crate and the JIT compile and pass their tests; a
decode test rejects an unknown spelling; a generator test checks that
`OpKind` and both `Literal` types equal the registry. Prior art: Cranelift's
[meta crate generates `Opcode` and its formats](https://github.com/bytecodealliance/wasmtime/blob/main/cranelift/codegen/meta/src/gen_inst.rs),
[MLIR ODS generates operation classes](https://mlir.llvm.org/docs/DefiningDialects/Operations/),
and CPython generates both
[`opcode_ids.h`](https://github.com/python/cpython/blob/main/Include/opcode_ids.h)
and [`Lib/_opcode_metadata.py`](https://github.com/python/cpython/blob/main/Lib/_opcode_metadata.py)
from `Python/bytecodes.c`. These precedents project language identities and
consumer metadata from one declarative authority. Molt uses Literal types for
Python so ordinary string wire transport needs no enum conversion.

---

## Fail-closed operation admission

The registry owns both the frontend MoltOp vocabulary and the SimpleIR wire
vocabulary. `tools/op_kinds/registration.py` projects existing mapper, control,
custody, field-role, and runtime-semantic declarations into generated membership tables.
`simpleir_preserved_kinds` registers wire carriers without granting new effect,
ownership, or target-support facts. `frontend_lowering_kind` records frontend
spellings whose serializer uses a different registered wire spelling. Each row
owns one `wire_kind` and its ordered `kinds` list. Multiple names preserve
frontend alternatives; an empty list declares direct wire production without a
frontend operation. All consumers use this projection for registration, effects,
exception observation and validation. The CLI's isolate dispatcher still emits
`string_eq` directly; the retired frontend startup-check operation has no
remaining serializer or optimizer lane.
`simpleir_backend_private_kinds` records target-owned operations (including
Luau exception-capture markers and string operations) that shared SSA must
re-lift. These registrations grant no effect, ownership or cross-target support
facts. Full-program admission rejects them at every public transport and checked
backend entrypoint, before preprocessing can discard operations. Function-level
shape validation and SSA admit them only for internal lowering and re-lifting;
frontend serialization also rejects them. The generated private-owner projection
and shared `validate_simple_ir_op_shapes` boundary enforce this distinction.

Frontend serialization validates all input kinds before optimization can discard
them, rejects registered operations without a serializer, and validates emitted
wire kinds. SimpleIR admission validates every function body before target
selection, pruning, or lowering, through the shared contract used by the MessagePack lease and the JSON
test constructors. Direct SSA lifting receives the
closed kind type while allowing the internal private vocabulary.
Unregistered operations report the kind and function instead of
being dropped or acquiring the preserved `Copy` carrier. Registered preserved
operations retain their existing lowering and target-specific admission.

`tests/test_frontend_op_kind_registry.py` scans every literal `MoltOp(kind=...)`
in the frontend and the serializer's complete resolved wire vocabulary against
the generated tables. Generator freshness tests keep the Python and Rust
projections synchronized.

## Predicate result, effect, and representation authority

The six rich comparisons are callback-capable, throwing, arbitrary-owned-value
operations at opcode scope. `predicate_semantics` selects equality, ordering,
truth conversion, or containment;
`comparison_scalar_domains` generates the identical exact-primitive pair policy
for the Python frontend and shared native/WASM Rust pipeline. Exact scalar pairs
produce bool; equality is total except for the warning-sensitive pairs declared
in `comparison_warning_pairs`, whose warning callbacks and exceptions remain
observable. Ordering is nothrow only within an ordering-enabled domain. Unknown
operands remain impure/DynBox.

Frontend memory effects and arbitrary-heap access are distinct projections.
The existing `frontend_effect_kind` rows may state a validated boolean
`may_access_arbitrary_heap` when the pre-serialization operation is narrower
than its mapped opcode. Thus a slot load or retain-only binding alias can
preserve receiver-class facts without pretending that all preserved `Copy`
operations are pure. Unknown operations remain invalidating; slot stores that
can release displaced owners remain arbitrary-heap boundaries.

Annotations, return hints, and subclass-accepting guards are not exactness proofs.
Frontend queries follow intrinsic defining operations; TIR's
`type_refine::extract_exact_scalar_map` propagates intrinsic producers, existing
scalar transfer rules, and SSA edges without importing those hints. The separate
`exact_scalar_result_type` fact preserves heap BigInt semantic exactness without
changing its boxed carrier. Refinement, DCE, GVN, LICM, exception elimination, and
representation floors consume the shared `op_semantics` facts. No rich comparison may
declare an operand-independent bool result or an unconditional bool projection.
SROA's reference-count-neutral stores consume the same exact-producer map and,
for integers, an inline-range proof. Its former constant-immediate table and
annotation/range-only fallback are retired; arbitrary Python arguments cannot
lose reference-counting stores merely because they carry scalar hints.
Truth and containment produce exact bool values on success without licensing
callback elimination: unknown truth operands and containment remain impure.
The manifest's `operand_arity` and `result_arity` share one operation-shape
admission across verification, effects, intrinsic result slots, guard hints and
scalar provenance. Fixed operands, variadic builders and key/value pairs are
explicit; a malformed producer cannot mint exactness or fall back to a pure
opcode effect. Double logical negation
can collapse to its input only when that input is an exact bool.

Initial lifting and refinement project scalar function return contracts from
the assembled exact-producer map, never annotation-derived arithmetic facts.
Generic `Pow` stays DynBox even with exact numeric operands: negative exponents
can change integer results to float, and fractional powers can produce complex.

At runtime, `object/ops_compare.rs` owns class-slot lookup, strict-subclass
reflected priority, NotImplemented fallback, and result custody. Equality values
and list/tuple ordering preserve arbitrary result identity. Truth boundaries
(container equality, sorting, C API bool requests) consume and release the owned
result and propagate truth-conversion errors. `object.__ne__` delegates to only
its receiver's equality slot; the common dispatcher owns reflection.

## Owned literal payload authority

`literal_payload_opcodes` records scalar and owned carrier shapes in the opcode
registry. The generator emits `LiteralPayloadKind`, the shared
`OwnedLiteralPayloadKind`, and their exhaustive opcode projections. IR admission
selects carrier validation through those facts, including canonical kind aliases.
String bytes remain lossless for surrogate code points, embedded NULs and empty
payloads; absent or conflicting carriers remain errors.

WASM derives its literal policy from that registry through
`molt.opcode_literal_payloads`. Its manifest owns materializer imports, scalar
seeds and backend lowering choices; authored `literal_payload` rows are rejected.
Materialization, scratch ownership and frame anchors use the shared owned enum;
absence is `Option::None`, so allocating owned scratch cannot accept a missing
payload shape. The registry and projection leaf are direct WASM generator inputs.

Source audits and generator module readers share `molt.rust_source_scan` lexical
offsets and Rust module declarations. Test-only file ownership excludes independent
oracles from production semantic debt, while a file also owned by production is
still audited. Test attributes mask exactly their item; later production siblings
remain visible. Guarded wildcard arms do not replace the unconditional match
default, and region boundaries ignore braces in comments and literals. The
structural metric baselines remain unchanged by this authority migration.

## Source target admission and structural debt

`AdmittedTargetProgram` borrows the validated input and owns the same function
representation plans produced by shared target admission. Rust's checked entry
creates this witness before its private source assembler can run; checked
publication still refuses accumulated lowering failures. The backend's internal
source fixtures retain their test-only path without granting production support.

`tools/op_kinds/runtime_requirements.py` composes registered wire kinds, minimum
runtime requirements, target profiles and numeric roles for both generated Rust
and Python consumers. The structural audit can exclude a literal dispatch domain
only when the actual source admission, immutable input, generated projections and
private checked-publication boundary establish that the domain cannot arrive.
Refusal-only handlers for those domains are deleted from the Rust backend.

The source audit does not infer a complete support promise from these facts.
Payload-dependent numeric/string domains, unknown spellings, wildcard dispatch,
and unresolved receiver/control flow remain obligations. Rust strings now consume
the shared byte/text literal carrier losslessly when UTF-8 is representable;
surrogatepass strings still expose the missing Python string representation.

## 1. Motivation — the bug class (5 proven instances)

A `MoltOp` produced by the frontend visitors is serialized to a JSON op whose `"kind"` spelling is the **wire contract** between the Python frontend and the Rust backend. Five components consume the registry's generated contract:

1. **Frontend emitter** — `src/molt/frontend/lowering/serialization.py` and extracted handlers emit registered wire spellings. Producer and serializer census checks detect unresolved expressions and unregistered output.
2. **TIR SSA mapper and reverse wire projection** — `kind_to_opcode` consumes `OpKind`. Registered operations without a first-class opcode use `OpCode::Copy` with typed `origin`; unknown spellings fail at decoding. The reverse projection returns `Option<OpKind>` because structured operations need no wire representation.
3. **LLVM lowering** — preserved-operation dispatch matches typed variants and normalized runtime ABI contracts, with a terminal diagnostic when no lowering applies.
4. **RC/alias classifier** — generated exhaustive facts distinguish ownership, binding views and explicit transparent aliases. The historical silent transparent-alias default is retired.
5. **Native + WASM SimpleIR dispatch** — exhaustive typed dispatch reaches handlers or an explicit refusal. `lower_to_simple` restores typed `origin` without an attribute spelling channel.

The proven failures:

- **(#1) `matches!`-oracle default-false** (the ModuleImportFrom lesson): an opcode added to the system but missing from a `matches!`-based effect oracle (`opcode_may_throw` / `is_side_effecting`) defaults to "no effect" → SCCP/LICM eliminate a side-effecting op.
- **(#2) `STATIC_TYPE_COUNT` stale base**: a hand-maintained count drifted from the enum it counted.
- **(#3) intrinsic resolver name ≠ symbol** (asyncio P0): the resolver keyed by name while the runtime queried by symbol.
- **(#4) inliner `__molt_closure__` literal duplication** (task #44): a string literal copied into two files drifted; fixed by a shared const.
- **(#5) kind-string drift** (this task): `serialization.py:633` emits `"floordiv"`; `ssa.rs:1798` recognized only `"floor_div"` → silent lift to `Copy{_original_kind}`; `matmul` (serialization.py:736) had **no mapper entry at all**. On stale bases this escalated to UAF under drop insertion.

The structural cause is identical in every case: **N copies of one table, no compiler-enforced agreement.** The fix is ONE table that generates all N copies + a CI sync test that turns drift into a build error.

---

## 2. Current checks and historical phase-1 enumeration

The current `tools/audit_op_kinds.py --check` checks resolved Python serializer
output against the wire registry and validates normalized boxed runtime ABI
contracts against exports. Unresolved computed Python output remains a hard
error. Its version-2 baseline contains only these two obligations, both empty;
the CLI refuses findings rather than accepting baseline waivers.

Rust kind membership, exhaustive facts and backend routing now compile against
`OpKind`; the old Rust string/slice scraper checks and their baseline categories
are retired. The structural audit still checks dynamic admission and refusal
behavior, which exhaustiveness cannot prove. The producer census is retained
because type closure does not prove that a variant has a live producer.

### Historical extraction and snapshot (June 2026)

The phase-1 audit extracted each component's table **directly from source** (never hand-copied) and printed the drift matrix. Its former extraction methods were:

- **Frontend (Python):** `ast`-based over `serialization.py` and extracted `serialization_*_ops.py` handler modules. Constant `"kind": "literal"` dict-value literals plus computed sites are resolved structurally:
  - `serialization.py:635` `op.kind.lower()` under `op.kind in ("ADD","SUB","MUL")` → `{add,sub,mul}`.
  - `serialization.py:647` `op.kind.lower()` under `("INPLACE_ADD","INPLACE_SUB","INPLACE_MUL")` → `{inplace_add,inplace_sub,inplace_mul}`.
  - `serialization.py:2419` `{"BOX":"box","UNBOX":"unbox","CAST":"cast","WIDEN":"widen"}[op.kind]` → `{box,unbox,cast,widen}`.
  - `serialization.py:4329` bare `op.kind` under `("gpu_thread_id",…,"gpu_barrier")` → the 5 gpu kinds.
  Resolution walks the AST parent chain to the enclosing `if op.kind == …`/`in (…)` guard, then interprets the local assignment (`.lower()` transform or dict-subscript). **An unresolved computed site is a hard error** (the extractor cannot prove the wire vocabulary).
  **Total: 431 emitted JSON kinds** (416 literals + 15 spellings from the 4 computed sites).
- **Rust `match` arms** (`kind_to_opcode`, `classify_copy_kind`, and handler drift checks): a line-anchored brace/comment-aware state machine. It locates `fn NAME`, finds `match X {`, brace-matches the body, then collects the string literals of every **top-level** arm pattern (left of `=>`), skipping `//`+`/* */` comments and `"strings"`, and skipping each arm body whether `{}`-block or comma-terminated. **Validated against floordiv/floor_div/matmul + `index` (a `{}`-block arm following another `{}`-block arm).** Failure modes (each absent in the parsed functions, asserted/documented): a `=>` inside a pattern literal (impossible — kinds are identifiers); raw strings `r"…"` in a pattern (asserted absent via `(?<![A-Za-z0-9_])r#*"`); macro-generated arms (none); nested `match` in a body (handled by the balanced-brace skip).
- **LLVM preserved-op handler slices** (`preserved_ops/{direct_ops,callable_ops,container_ops}.rs`): dedicated LLVM coverage is extracted from the local `HANDLED_KINDS` slices that `preserved_ops/op_family.rs` routes. The audit separately compares each slice to its adjacent `match kind` body and reports `llvm_preserved_handler_routing_drift` as a dangerous cell if they diverge.
- **`matches!(…)` arms** (`copy_kind_mints_owned_value`, `copy_kind_is_inert_marker`, `copy_kind_is_explicit_transparent_alias`, `copy_kind_is_explicit_no_heap_move`): balanced-paren extraction of the macro body's literals + `.starts_with("PREFIX")` prefix rules.
- **Runtime ABI surface:** generic direct/preserved eligibility comes from normalized boxed-call contracts. Runtime export scanning verifies machine shapes; it never upgrades raw i64 carriers into object values. Fixed/custom declarations and residual raw/mixed helpers remain separately audited.
- **Structural/pre-SSA consumed kinds** (not routed through `kind_to_opcode`): **owned** by `[[simpleir_control_kind]]`, generating `tir::is_structural`, CFG block-boundary helpers, and `lower_from_simple` pre-SSA membership. (Drift-proof: a new structural/pre-SSA/SSA-only kind must be classified in the registry before generated consumers or the audit accept it.)
- **Native/WASM SimpleIR arm presence** (advisory): native coverage now unions the extracted `function_compiler/fc/*::HANDLED_KINDS` op-family authorities (plus inline dispatch slices) with the legacy textual `function_compiler.rs` arm scan, so decomposition does not hide real native handlers from the audit. WASM still uses a textual scan for arm-shaped `"a" | "b" … =>` tokens (every OR-alternative captured). **Advisory only** — textual scans can over-/under-count (guards, bindings, unrelated helper arms); never a sole basis for a disposition.

### Source table sizes (current worktree, 2026-06-13)

| table | size |
|---|---|
| frontend emitted JSON kinds | **431** (416 const literals + 4 computed sites resolving to 15 spellings) |
| `ssa.rs kind_to_opcode` arms | 150 |
| LLVM preserved-op handler slices | 157 |
| classifier OwnedValue allow-list | 48 (+ `vec_*` prefix) |
| classifier InertMarker arms | 13 |
| classifier transparent-alias set | 207 |
| classifier no-heap-move (alias) set | 7 |
| structural/pre-SSA consumed kinds | 23 |
| runtime `molt_*` extern exports | 3531 |

---

## 3. The authoritative-layer decision: serialization JSON kind, NOT MoltOp vocabulary

There are two candidate "kind" vocabularies:

- The **`MoltOp.kind`** vocabulary — usually uppercase (`"FLOORDIV"`, `"MATMUL"`, …), with explicit `frontend_lowering_kind` rows owning non-default spellings such as lowercase `ret` and `ret_void`. Registration, effects, and other generated frontend facts share the ordered `kinds` projection; an empty list means there is no frontend identity for that wire operation.
- The **JSON `"kind"`** vocabulary — lowercase, emitted by `map_ops_to_json` (`serialization.py:396`).

**Decision: the JSON `"kind"` string is the single source of truth for the cross-component contract.** Rationale:

1. The `MoltOp.kind` vocabulary is **fully internal to the frontend** — it is consumed in its entirety by `map_ops_to_json` and never crosses the process boundary. Every backend component (ssa.rs, lowering.rs, alias_analysis.rs, function_compiler.rs, wasm.rs) keys on the **JSON kind**.
2. `map_ops_to_json` is already a **translation boundary** (frontend MoltOp → lowercase JSON, with folds/fusions). Several MoltOp kinds map to a different JSON kind (`BOX`→`box`, `INPLACE_ADD`→`inplace_add`) and some MoltOp kinds produce *no* JSON op (folded) or a *different* JSON op (e.g. `ADD`→`const_bigint` on overflow fold). Making the upstream MoltOp vocabulary "authoritative" would not capture what actually reaches the backend.
3. The proven bug (#5) was a **JSON-kind** drift (`"floordiv"` vs `"floor_div"`), not a MoltOp drift.

Phase 2's table is therefore **keyed by the emitted JSON kind**. (The MoltOp→JSON translation in `map_ops_to_json` remains the frontend's business; the registry constrains its *output* vocabulary, not its internal enum.)

---

## 4. Historical drift matrix — June 2026 dangerous-cell findings

The audit records drift observations and bug preconditions. Each finding is limited by its source authority: frontend dormancy does not establish whole-pipeline deadness, and an owned boxed return does not establish heap allocation. Emitted-but-unmapped is intentional for preserved `Copy{_original_kind}` operations with valid lowering.

| category | count | meaning |
|---|---|---|
| `llvm_coverage_gap` | **0** | emitted + unmapped + NOT llvm-covered (no arm or ABI-exact runtime fallback) → **LLVM build-fails loud** (fail-loud guard). **EMPTY.** |
| `ownedvalue_llvm_gap` | **0** | OwnedValue + not llvm-covered → the UAF/double-free precondition. **EMPTY = the LLVM fatal contract holds.** |
| `classifier_silent_fallthrough` | **0** | emitted + unmapped + classifier fell to `_ => TransparentAlias` (no explicit class) + is a real runtime op (`molt_<kind>` exists). **EMPTY = known transparent-alias decisions are table-visible.** |
| `simpleir_lane_gap` | **0** | emitted + unmapped + no native AND no wasm arm AND no symbol → nothing can lower it on the SimpleIR lanes. **EMPTY.** |
| `mapped_never_emitted` | **45** | a mapper arm the frontend never emits — mostly round-trip or explicit alias spellings (benign); `floor_div` is now an explicit alias of canonical `floordiv`. |
| `ownedvalue_never_emitted` | **0** | a OwnedValue spelling absent from frontend serialization; internal producers may still require it. |
| `llvm_boxed_runtime_abi_mismatch` | **0** | normalized object-value/void call contracts whose parameter or result shape disagrees with runtime exports. Dedicated raw machine declarations do not authorize generic calls. |

### 4.1 Disposition of every dangerous category

**`ownedvalue_llvm_gap = 0` and `simpleir_lane_gap = 0` are the headline:** on current main there is **NO silent miscompile and NO UAF from kind drift.** The original floordiv-class *silent* miscompile (operand-0 passthrough on LLVM) was already closed by a dedicated LLVM `"floordiv"` arm (lowering.rs:10325) and the universal LLVM fail-loud gate (lowering.rs:2410). Every remaining gap is either fail-loud (a build error) or leak-safe (a non-UAF reference leak).

**`llvm_coverage_gap` (26) — LATENT, fail-loud.** All 26 have native+wasm coverage; they fail-loud on LLVM only. Breakdown:
- **18 async/concurrency runtime ops** (`block_on`, `spawn`, `call_async`, `cancel_token_*` (8), `cancelled`, `cancel_current`, `chan_drop`, `future_cancel{,_clear,_msg}`, `promise_set_{result,exception}`, `task_register_execution`, `thread_submit`). These have runtime functions under **different spellings** (e.g. `spawn`→`molt_thread_spawn`, not `molt_spawn`), so the LLVM `molt_<kind>` probe misses them. *Disposition: latent LLVM gap* — the asyncio runtime surface is less mature on the LLVM lane; an async-heavy program targeting LLVM would hit a build error (not a miscompile). Repro sketch: `asyncio.run(main())` with a `create_task`/cancel path, `--target llvm`.
- **3 repr-identity ops** (`cast`, `widen`, `copy_var`). On NaN-boxed values these are **identities**; native/wasm lower them as operand-0 passthrough (`"box"|"unbox"|"cast"|"widen" => op` at function_compiler.rs:1490; wasm.rs:12511). On LLVM they carry `_original_kind` (set), so they hit the fatal gate. *Disposition: latent LLVM gap with a trivial fix* — add an identity arm to `lower_preserved_simpleir_op` returning operand 0. `copy_var` is emitted by the string-split-field fusion (`serialization.py:267`), so the trigger is narrow. Repro sketch: a program whose only `.split()[i]` consumers fuse, `--target llvm`.
- **2 loop-IV ops** (`loop_index_start`, `loop_index_next`). Consumed specially by `lower_from_simple.rs:201/278` (folded into a counted-loop IV) — they should never reach `kind_to_opcode`'s Copy fallback on the lift. *Disposition: benign* (structural-IV machinery; the audit flags them only because they are not in the CFG leader/terminator helpers — they could be added to the derived structural set in phase 2).
- **1 other** (`object_set_class`). It has native+wasm coverage, and shares `class_apply_set_name`'s native arm, but no LLVM arm. *Disposition: latent LLVM gap* — `obj.__class__ = C` on the LLVM lane fails loud. Repro sketch: `obj.__class__ = C`, `--target llvm`.

Closed in the current audit: the repr-identity ops (`cast`, `widen`, `copy_var`) now have explicit LLVM identity arms that bind result values to operand 0, matching the native/WASM NaN-box passthrough contract without weakening the terminal fail-loud guard. The loop-IV helpers (`loop_index_start`, `loop_index_next`) are also closed as LLVM-gap false positives: `[[simpleir_control_kind]]` marks them as `pre_ssa_rewritten`, and the audit derives that pre-SSA consumed set directly from the registry. Runtime fallback coverage now derives from normalized boxed-call semantics, with export shape checked separately. Async/cancellation/channel/thread operations and void side effects (`print_newline`, `spawn`) share that generated authority. An i64 carrier alone cannot authorize the generic path. The pointer-ABI operation `object_set_class` has dedicated LLVM lowering to `molt_object_set_class`. Field assignment has one `store`/`guarded_field_set` contract; unchecked initializer spellings and their duplicate LLVM arms are retired. `call_async` is closed by reusing the LLVM task-frame allocation authority already used by `AllocTask`, plus the native-compatible `molt_async_sleep` constructor special case.

**`llvm_boxed_runtime_abi_mismatch = 0` — required invariant.** Both ABI audits consume `runtime_boxed_call_specs` from the canonical manifest normalizer. Value and void calls share one semantic authority; a missing export or incompatible shape is a finding before frontend emission. The old handwritten void-only table and audit schema are retired.

**`classifier_silent_fallthrough = 0` — CLOSED.** The 207 table-visible transparent-alias decisions now live in `classifier_transparent_alias`, a generated table distinct from `classifier_no_heap_move`. This preserves the same leak-safe drop-insertion behavior (`TransparentAlias`, never `OwnedValue`) while making each known decision explicit: a future ownership promotion must move the kind out of the transparent-alias table and into `classifier_owned_value` with matching backend evidence, rather than hiding behind the `_ => TransparentAlias` default.

**`mapped_never_emitted` measures frontend emission.** The production
module phase operates on TIR. It does not project every function back to
SimpleIR and lift it again. An alias or transport test can explain why a
mapper accepts a spelling. Neither establishes a production source. The
registry spells floor division `floordiv` and identifies `floor_div` as an
alias. The transport emits the canonical spelling.

D5 and D6 measure absence from the Python serialization handlers. They do not
enumerate typed pass producers. For example, terminal ownership in
`drop_insertion/activation.rs` constructs `StateSet`, `IsPending`, and
`TaskWait`. Their typed shapes and mapper spellings belong to `op_kinds.toml`;
`lower_to_simple/op_lowering.rs` serializes them through
`opcode_canonical_kind_table`. Their `state_set`, `is_pending`, and
`task_wait` spellings therefore remain valid frontend-dormancy observations,
not dead operations or missing mappings. Neither a backend handler nor a
runtime callable by itself proves that a producer emits an operation.

The human report and baseline diagnostics share category-specific guidance.
This reporting distinction does not exempt names or change the exact baseline
gate: new and stale category members still fail until their source changes are
reviewed. Counts of D5/D6 observations are not counts of unreachable operations.

---

## 5. Phase-2 mechanism (the recommendation, 5 lines)

Current schema note: `op_kinds.toml` now also owns `result_arity`
(`zero`, `one`, `two`, or `variable`) and generates
`opcode_fixed_result_count_table`, so TIR verification consumes the registry
instead of maintaining a parallel opcode-to-result-count match. The generator
rejects `variable` unless the opcode is on the audited context-dependent
whitelist, so fixed-result opcodes cannot quietly escape verifier coverage.
The same table owns opcode-intrinsic result types through
`operand_independent_result_types`, generating result-indexed
`opcode_operand_independent_result_type_table` and
`opcode_operand_independent_result_tir_type`. Operand-dependent producers
(`Div`, shifts, arithmetic, `and`/`or`, indexing, iterators, calls, and tuple
builders) deliberately stay absent so `type_refine.rs` proves them only from
operand/attr facts. Checked arithmetic declares `[i64, bool]`; unboxed iteration
declares `[operand, bool]`, preserving the dependent payload and exact status
separately. Exception-pending reads are exact Boolean producers but remain
impure mutable-state observations. No result fact licenses code motion.
The exact and proven maps consume each intrinsic scalar result slot before and
after type refinement: an unknown iterator still produces a proven Boolean
status, not a proven element or a nonthrowing/pure iteration operation. The
shared result-slot regression family owns this distinction across producers.
`block_versioning.rs` and `strength_reduction.rs` consume the generated intrinsic
table instead of private opcode matches; `gvn.rs` also consumes it as part of
value-key/type gating. Branchless counting consumes the shared exact-scalar map
and lazy value-range proof, requiring a nonallocating inline counter increment
and exclusive CFG arm predecessors instead of maintaining its own type map.
GVN numbering eligibility is also table-owned as a role lattice:
`gvn_always_numberable_opcodes`, `gvn_type_gated_numberable_opcodes`, and
`gvn_value_keyed_constant_opcodes` and `ssa_name_opcodes` generate
`opcode_gvn_numbering_role_table` plus
`opcode_gvn_value_key_spec_table`, keeping unconditional CSE, primitive-gated
CSE, same-block constant payload keys, and attr-sensitive numbered ops separate.
`ConstBigInt` is value-keyed by its exact decimal `s_value` payload, but still
does not seed type-refine guard proof because its result type is `DynBox`. Type-refine's
proven-map literal seeds are separate generated facts
(`proven_result_type_seed_opcodes` feeds
`opcode_is_proven_result_type_seed_table`) so payload identity and guard-proof
seeding cannot accidentally share a private pass-local opcode list.
Type-refine result-type membership is generated as two rule lattices:
`type_refine_attr_result_type_rules` feeds
`opcode_type_refine_attr_result_type_rule_table` for attr-derived class, call,
guard, and Copy-original-kind facts, while `type_refine_operand_type_rules`
feeds `opcode_type_refine_operand_type_rule_table` for operand-dependent
arithmetic, boolean, bitwise, iterator, indexing, tuple, Copy, BoxVal, and
UnboxVal rules. `type_refine.rs` owns only the rule semantics and live
operand/attr parsing, not private opcode membership.
Call graph and CallFacts share `visit_sites`, an exact-site stream of
the mandatory `may_call_python` opcode effect, exact scalar primitive matrix,
GPU source provenance, and fixed-slot load/store lifetime facts. Callback
capability is independent of throwing and global-memory effects. Unknown
preserved Copy operations fail closed; actual value identity and independent
`callback_free_copy_kinds` contracts provide explicit exemptions. Trace entry
and exit preserve non-owning custody but are effectful, so alias analysis,
overflow peeling, and exception capture cannot ignore their callbacks. Direct targets retain
the existing source-role authority. Native leaf classification runs after
lifetime finalization so explicit release callbacks also prevent guard elision.
`async_work_poll_after_kinds` is solely the preserved call-return polling
protocol; it does not classify Python call edges.
SCCP constant folding now follows the same shape:
`sccp_constant_seed_rules` feeds `opcode_sccp_constant_seed_rule_table` for
constant constructors the lattice can seed from attrs, and
`sccp_constant_eval_rules` feeds `opcode_sccp_constant_eval_rule_table` for
foldable arithmetic, comparison, unary, list/dict, and tuple-as-list rules.
`sccp.rs` owns attr parsing, overflow refusal, Python division/mod/pow behavior,
compound-size caps, and concrete fold semantics, not opcode membership.
Value-range integer reasoning is also table-owned:
`value_range_transfer_rules` feeds `opcode_value_range_transfer_rule_table` for
modeled interval transfer functions, `value_range_const_fold_rules` feeds
`opcode_value_range_const_fold_rule_table` for checked integer constant folding
used by constant-mask and container-length derivation, and
`value_range_cond_narrow_rules` feeds
`opcode_value_range_cond_narrow_rule_table` for loop-guard true-edge upper-bound
narrowing. `value_range_container_length_rules` feeds
`opcode_value_range_container_length_rule_table` for fixed literal builders,
list-repeat candidates, and `len(...)` calls. `value_range.rs` owns the interval
formulas, saturation, Python shift/mod semantics, CFG polarity checks,
symbolic-len recording, builtin-name and operand-shape validation, copy
resolution, and raw-lane soundness boundary; it does not carry private
opcode-membership lists.
Range loop devirtualization pattern membership is generated too:
`range_devirt_roles` feeds `opcode_range_devirt_role_table` for the
CallBuiltin/GetIter/IterNextUnboxed roles in the `range(...)` iterator pattern.
`range_devirt.rs` owns builtin-name checks, operand/result shape, loop-header
role, dominance, and CFG validation; the registry owns only the closed
opcode-role lattice.
SSA attr transport is generated too:
`ssa_name_opcodes` feeds `opcode_has_ssa_name_table`, and
`ssa_original_kind_preserving_kinds` feeds
`simpleir_kind_preserves_original_kind_for_ssa`. `ssa.rs` owns live value
resolution and attr insertion while the registry owns string payload key routing
and mapped `_original_kind` preservation spellings.
The TIR pass fuzzer's fixed-shape opcode palette is registry-owned too:
`fuzz_tir_opcode_shapes` generates `FUZZ_TIR_OPCODE_SHAPES`,
`opcode_fuzz_tir_operand_count_table`, and
`opcode_fuzz_tir_attr_payload_rule_table` for
`runtime/molt-backend/fuzz/fuzz_tir_passes.rs`. That fact is deliberately
tooling-only operand and synthetic-attr generation shape; result counts still
come from `opcode_fixed_result_count_table`, and variable-result opcodes such as
`Copy` are rejected from the fixed-shape palette.
Drop-insertion suspension retain points are generated as a distinct ownership
fact: `drop_insertion_suspension_point_opcodes` feeds
`opcode_is_drop_insertion_suspension_point_table`, so `drop_insertion.rs`
retains live owned values across StateYield/channel/high-level yield ops without
using the broader state-machine legality set as a proxy.
`drop_insertion_return_deferral_barrier_opcodes` separately feeds
`opcode_is_drop_insertion_return_deferral_barrier_table`, keeping explicit
IncRef/DecRef/Free rails as the single registry-owned answer for roots that
cannot be extended to return-boundary cleanup.
Exception metadata has separate generated facts for separate invariants:
`exception_label_opcodes` identifies which TIR ops may carry a typed function-local
exception label. `exception_transfer_edge_opcodes` owns the subset that contributes
implicit CFG transfer edges. `exception_region_nesting_roles` feeds
`opcode_exception_region_nesting_role_table` for TryStart/TryEnd lexical
nesting. DCE and SCCP own their try-depth traversal and dead-op/constant-fold
policy; the registry owns only the Enter/Exit role for the closed opcode set,
so nesting cannot drift into private TryStart/TryEnd matches beside the
label/transfer facts. The CFG derives which transfer edges bind their target's
arguments from the transfer and nesting facts
(`dominators::exception_edge_binds_handler_arguments`): a transfer edge whose op
enters a region is a registration, which keeps its handler reachable but binds
nothing.

Block retirement is owned by `TirFunction::retain_blocks`: it validates retained
terminator and exception-label references atomically, then removes blocks and
their label/value projections together. `structural_block_roots` includes every
loop metadata key and endpoint. A transform replacing a loop calls
`retire_loop_metadata` explicitly; dropping a live loop relation is not a cleanup
side effect. `block_retirement_metadata_roots` supplies reusable read-only
constraints for batched discovery such as branchless counting. Region-replacing
transforms use `validate_block_retirement` before mutation or staging: the plan
names retired blocks and loop owners, explicitly rewired incoming ordinary
targets, and whether it replaces the function entry. Every incoming ordinary
edge from outside that region must survive or target a declared rewiring,
including edges from unreachable or metadata-only retained blocks. Retired
source edges disappear with their source; labels inside cloned source remain
protected and are not authorized by ordinary-edge rewiring. Unrolling and
fusion share this preflight, rather than discovering incomplete rewiring after
mutating IDs, statistics, operations or loop metadata. Commit validation still
checks that the transform fulfilled its plan.
DCE, SCCP, branchless counting, loop unrolling and generator fusion
share this authority. Retention reachability uses the canonical iterative CFG
traversal with `CfgEdgePolicy::Retention`, which includes non-executable label
custody such as `TryEnd`. `Full` remains executable edges only; preserving a
block for metadata never manufactures an executable predecessor or type proof.

Generator poll-body eligibility is table-owned as a role lattice too:
`generator_fusion_poll_required_yield_opcodes` and
`generator_fusion_poll_reject_opcodes` generate
`opcode_generator_fusion_poll_role_table`, so `generator_fusion.rs` no longer
decides required-yield, reject, or neutral opcodes with a private `StateYield` /
`YieldFrom` / async-state hand match. `generator_fusion_iter_use_roles`
separately feeds `opcode_generator_fusion_iter_use_role_table` for the
IterNext/Is roles in the raw-iterator use scanner; the pass owns operand
position and terminator-use proof.
The registry also owns `state_machine_opcodes` and generates
`opcode_is_state_machine_table`; linear CFG transforms such as the TIR inliner
and module-slot promotion consume that table instead of carrying private
generator/async opcode sets. `lowered_state_machine_body_opcodes` separately
feeds `opcode_is_lowered_state_machine_body_table`, the opcode half of
`TirFunction::has_state_machine` beside the non-opcode `StateDispatch`
terminator check. `resume_state_publisher_opcodes` feeds
`opcode_publishes_resume_state_table`, which `repeated_blocks` reads to follow
a suspension to the block it resumes at. Raw-i64 arithmetic also uses generated opcode facts:
`checked_int_loop_rules` names the checked opcode of each exact-int
arithmetic opcode, so loop versioning (`checked_int_loops.rs`) carries no
pass-local opcode match beside the registry. (`overflow_peel_guard_compare_opcodes`
and `overflow_peel_body_pure_opcodes` were deleted on 2026-11-16 with
`overflow_peel.rs`, which `checked_int_loops.rs` replaced.)
(`i64_overflow_box_dispatch_opcodes`, `i64_checked_overflow_triple_opcodes`
and `lir_verify_rules` were deleted on 2026-11-11 with their last consumer,
the LIR lowering and verifier.)
Boxed augmented-assignment dispatch is generated too:
`boxed_runtime_inplace_dispatch_opcodes` feeds
`opcode_uses_boxed_runtime_inplace_dispatch_table`, so LLVM lowering asks the
registry whether a first-class opcode's boxed runtime fallback must call
`molt_inplace_*` and try `__i<op>__` before binary/reflected dunders. The
preserved-Copy `inplace_*` spellings remain string namespace facts carried by
`_original_kind`; this generated predicate owns the first-class OpCode half.
Refcount balance accounting is generated too:
`refcount_balance_inc_opcodes` / `refcount_balance_dec_opcodes` produce
`opcode_refcount_balance_role_table`, so `refcount_elim.rs` consumes a typed
Increment/Decrement/neutral role instead of private IncRef/DecRef hand-sets.
Escape allocation-site tracking is generated as well:
`escape_alloc_site_opcodes` produces `opcode_is_escape_alloc_site_table`, so
`escape_analysis.rs` tracks fresh allocation roots without carrying a private
Alloc/ObjectNewBound/Build*/AllocTask hand-set beside the registry.
Generator poll fusion eligibility is generated as a role table too:
`generator_fusion_poll_required_yield_opcodes` /
`generator_fusion_poll_reject_opcodes` produce
`opcode_generator_fusion_poll_role_table`, so `generator_fusion.rs` tests for
required-yield and rejecting poll opcodes without a private state-machine
hand-set. `generator_fusion_iter_use_roles` produces
`opcode_generator_fusion_iter_use_role_table`, keeping IterNext and optional
None-guard membership out of the iterator-use scanner.

1. **One table** `runtime/molt-ir/src/tir/op_kinds.toml` — rows `(canonical_kind, aliases[], semantics_class, arity, mapper_opcode|"copy", classifier_class ∈ {owned_value, transparent_alias, inert_marker, structural}, may_throw, side_effecting, purity ∈ {pure, pure_may_throw, impure}, backends_required[], runtime_symbol?)`.
2. **One generator** `tools/gen_op_kinds.py` (modeled on `tools/gen_intrinsics.py`) renders `runtime/molt-ir/src/tir/op_kinds_generated.rs` (the `kind_to_opcode` arms, the reverse `opcode_canonical_kind_table` backend spelling authority, the `classify_copy_kind`/`copy_kind_mints_owned_value` arms, generated `ALL_OPCODES`, and the typed effect-oracle arms) AND `src/molt/frontend/lowering/op_kinds_generated.py` (the canonical-spelling constants, raising/skip/binop tables, and pre-serialization frontend effect classes the emitter and midend use).
3. **One sync test** `tests/test_gen_op_kinds.py` (modeled on `tests/test_gen_intrinsics.py`) re-renders in memory and `assert_eq`s against the checked-in generated files → **drift = build/test error**.
4. **The effect oracles hook the same table:** `OpCode::definition().effects.nothrow`, `OpCode::definition().side_effecting`, and `OpCode::definition().effects` are generated from the `may_throw`, `side_effecting`, `purity`, and `may_access_arbitrary_heap` columns, then consumed by `effects.rs` with no pass-local opcode lists. Impure opcodes default to arbitrary heap access; pure classes default false, and only positive runtime evidence may mark an impure opcode local. Callback-capable reads (`LoadAttr`, `Index`, dynamic `LEN`/attribute/`isinstance` helpers), module reads, and replacing typed-slot stores retain the coarse floor because callbacks or old-value finalization can mutate unrelated captured state. Only exact-site pristine/boxed-neutral evidence from the shared typed-slot planner discharges the replacing-store destructor path; spelling is not proof. Guarded field get/set operations fail closed because a guard miss can use generic attribute dispatch. The frontend projects the same axis as `FRONTEND_ARBITRARY_HEAP_EFFECT`; it may recover callback freedom only from exact built-in producer provenance, truthiness predicate facts, and the existing exact-list write-alias authority. Annotations and raw type-tag guards admit subclasses and are not callback-absence proof. A new opcode or frontend op-kind **requires** an explicit effect classification (kills bug-class instance #1 — the `matches!`-default-false trap — and the frontend private-set drift class).
5. **Generated facts require real consumers:** the dormant deforestation iterator-fusion lane and its barrier table are retired. Its yielded-element/iterator confusion and unconsumed `fused` tags did not implement a valid backend protocol. Tuple scalarization and the separate generator-fusion pass retain their real execution paths and authorities.
6. **Raw-i64 arithmetic lowering is table-owned too:** `i64_overflow_box_dispatch_opcodes` generates `opcode_requires_i64_overflow_box_dispatch_table`, `i64_checked_overflow_triple_opcodes` generates `opcode_supports_i64_checked_overflow_triple_table`, and `i64_zero_divisor_guard_opcodes` generates `opcode_requires_i64_zero_divisor_guard_table`, keeping overflow custody, checked-triple eligibility, boxed-dispatch retention, and proven-nonzero elimination on generated opcode facts.
7. **The terminal state becomes generated-exhaustive:** the LLVM fail-loud gate and the classifier `_ =>` default survive ONLY as a defense for kinds the table forgot — and the sync test makes "the table forgot" a build failure, so the fail-loud path becomes statically unreachable for any in-table kind (it stays as the runtime backstop, now provably dead for known kinds).

---

### Primitive operation result and effect facts

`molt-ir::tir::op_semantics` owns operand-dependent scalar results and effects
for arithmetic, bitwise, comparison, truth, containment and value-selection
operations. It replaces the predicate-only authority. The generated primitive
effect cases and comparison/warning domains remain in `op_kinds.toml`, shared
with the Python frontend. `TirType::semantic_type` removes storage wrappers;
it proves neither exact builtin provenance nor a physical unboxed carrier.
Boolean arithmetic and arbitrary-size integer arithmetic produce semantic
integers; Boolean bitwise pairs preserve Boolean results, but shifts do not.
Bytes/text concatenation and repetition preserve their sequence family and
retain length/size exceptions. Power results remain value-dependent.

Optimization effects consume only `extract_exact_scalar_map`, not annotations
or subclass-admitting guards. Ordinary type inference may consume result types
without using their effects. Representation projection removes scalar hints
before adding exact producer facts and separately requires integer range or
overflow evidence. Missing facts, malformed operators, callback-capable types,
version-dependent Boolean inversion and warning-sensitive bytes comparisons
retain conservative effects. IR result/effect-pair tests cover boxed and
unboxed forms; pass tests prove exact arithmetic-to-comparison transfer while
keeping annotated parameters out of effect and representation admission.

Unresolved SSA operands remain lattice bottom through governed operator results;
they must not widen to dynamic merely because a producer's block has a larger
ID. Effects remain conservative until convergence. Loop tests permute block
identities and retain exception-edge widening. Frontend callback boundaries use
instance effects, not a list of CALL spellings: operators and finalizing heap
mutations invalidate guards and cached heap reads. Exact builtin producers can
recover native length/index reads; annotations cannot. Mutable-object `TYPE_OF`
is a heap read, and arbitrary attribute access retains callback observability.

Reference-count cancellation preserves zero transitions: only a retain followed
by a release can cancel, across callback- and exception-free intervals. A unique
predecessor block is not proof of a unique entry: the shared exception-edge
authority can expose an earlier transfer from that same block, and a function
entry has an implicit initial arrival. Cross-block pairing rejects both cases
while retaining ordinary straight-line optimization. SCCP compound facts are
immutable tuples/ranges; mutable list/dict/set producers do not seed constants.
Generated operation shapes govern admission before invalid IR can become a
constant or lose its diagnostic.

SCCP call admission must follow executable identity and the production ABI:
`CallMethod` receives a bound callable, not a receiver value, so a method-name
hint cannot authorize direct receiver evaluation. Generic builtin lookup is not
an import of a dotted module name or proof of a fixed constructor. Truthiness
uses the first-class `Bool`/`Not` operations; dedicated `range_new` retains its
explicit three-operand primitive identity. Constant materialization is bounded
before allocation by recursive tuple cost and UTF-8 payload size.

Host evaluation is not target conformance: integer division may fold through
f64 only when both operand conversions are exact. Float power/divmod and host
transcendental calls remain executable until shared target semantics establish
their values and exceptions. Ordered min/max folds preserve the selected
operand's NaN and signed-zero bits. These admission rules prevent compiler
misfolds; they do not claim that the runtime's float-divmod or versioned Unicode
implementations are conformant. Those consumers still require shared semantic
authorities and native/WASM differential execution.

### One staged definition per operation (HF-1080)

Ruling (integrator, 2026-12-11): an
operation's meaning is authored once, as a staged definition over a small
primitive interface. Four instances read it: concrete (values), staged (the TIR
builder), abstract (type × constant × range, with joins) and symbolic
(SMT-LIB). The trusted base is P primitives × 4 instances, each primitive
checked once per instance, not N operations × M domains. The Lean boxed-word
cell already checks the word generators the primitives call.

The Add trial settled the following interface.

- Two-level predicates (`Static(bool)` or `Dynamic(value)`): a tag test that
  the facts decide at staging time folds, so a raw operand emits no test.
- First-class labels (join points): `label`, `place`, `guarded(tests, fail,
  arm)` and `leaf_and_join`. The body names where control goes; the instance
  owns the blocks.
- Lazy tests: each test opens its own check block, and every failure of an arm
  goes to one shared label.
- Value primitives: `is_inline_int`, `is_float_word`, `unbox_int`,
  `unbox_float`, `int_add(a, b, overflow_label)`, `int_to_float`,
  `float_add`, `box_int` and `box_float`.

Evidence (numeric Add, farm molt-linux; recovery branch
`add-trial-scratch-20261211`, commit `88b03fd993`, never for landing):

- The staged instance, run inside the real pass, equals `expand_numeric` op
  for op, with proofs, types and block arguments, on 11 distinct expansion
  shapes out of 13 fact combinations built from trusted producers. A vacuity
  guard caught the two combinations the pass leaves unexpanded.
- The concrete instance matched CPython 3.15.2 `operator.add` on 676 type
  pairs with 0 mismatches. Only the 289 fast-arm pairs are evidence for the
  expansion.
- The kill criterion (the staged form emits more than the expansion) tripped
  once: eager tests added a tag test on the float path. Labels, lazy tests and
  two-level predicates are what that forced.

Stays as code, with its owner: lowering policy (`fast_path_expansion`
admission, HF-821), loop analyses (`docs/design/optimizer_foundation.md`), host
float folding (this design, above), the runtime's dispatch order (`molt_add`
tries bigint first) and user-code arms (`__add__`/`__radd__` dispatch in the
runtime).

Two remainders. The arm admission rules live in the staged instance's
`admits`: the raw-bool rule is representation policy, but the full-range-int
rule (a full-range int converts to float inexactly) is a semantic precondition
that belongs in the body. The exact-result proof comes from
`op_instance_facts` and `Nothrow` from `RaiseFacts`, not from the abstract
instance. The trial did not reach a `raw_result` expansion or an exact-result
proof with an exact float operand.

Prior art (checked 2026-12-11 against the source named; no checked work
derives all four instances from one source):

| Work | Source | License | Idea taken |
|---|---|---|---|
| CPython cases_generator | <https://github.com/python/cpython/blob/main/Tools/cases_generator/README.md> | PSF | Generated metadata from one definition; its optimizer reads a second copy (`optimizer_bytecodes.c`), the drift HF-1080 avoids |
| Deegen / LuaJIT Remake | <https://arxiv.org/abs/2411.11469> | not checked | Fast arm and slow path from one definition |
| Crocus (Cranelift ISLE) | <https://par.nsf.gov/biblio/10546563> | Apache-2.0 with LLVM exception (wasmtime; from memory) | Per-primitive SMT specifications for lowering |
| Wasm SpecTec | <https://arxiv.org/abs/2311.07223> | not checked | One definition with a generated reference interpreter |
| Sail | <https://ocaml.org/p/sail/latest> | BSD-2-Clause | Concrete and symbolic instances from one source |
| Lightweight Modular Staging (Rompf, Odersky) | <https://infoscience.epfl.ch/record/150347> | paper | Static and dynamic values; a staged `if` folds a static condition |
| Tagless-final (Carette, Kiselyov, Shan) | <https://www.cas.mcmaster.ca/~carette/publications/jfp.pdf> | paper | One term interface with many instances |
| Truffle | <https://arxiv.org/abs/1611.09906> | paper | Fast paths by partial evaluation of one implementation |
| Abstracting Definitional Interpreters (Darais et al.) | <https://arxiv.org/abs/1707.04755> | paper | **Unverified**: only the abstract was readable; the abstract instance by swapping the monad is from memory |

### Executing the definition (HF-1069, HF-1075, HF-1080)

The smallest useful boundary is one verified function, one immutable input
tuple and the sequence of its actual transformations. A broken rewrite can
survive the structural verifier, and two broken rewrites can cancel. Compare
the initial observation with **each** intermediate body, including cleanup
and restoration of a snapshot. Keep CPython independent. Agreement between
two clients of one faulty definition is weak evidence about Python.

#### What owns a fact

- `op_kinds.toml` owns the operation, signature, effects and links to the
  existing checked-demotion and expansion rules. The verifier and the
  optimizer already read those generated rules. Adding a second set of
  effect or arity declarations for execution would reintroduce drift.
- `molt-scalar` owns exact builtin Add, Sub and Mul on scalars. One closed
  Rust value identifies the primitive across layers. Signed input words
  widen to i128 before any narrowing. The runtime can promote, checked
  instructions return the low word and overflow, and an abstract evaluation
  can decline a result. Constant folding keeps its NaN policy. Interval
  arithmetic reads the same operation at its extrema. The integer and float
  builders take that value all the way to instruction selection in Cranelift
  and LLVM (including wasm32). The interpreting builder consumes it too.
  A new variant forces exhaustive Rust matches at those boundaries.
- `NumericDomain` carries integral and floating operands through promotion,
  result inference, late arm selection and execution. The runtime uses the
  same arithmetic operation for borrowed and owned big integers. Its common
  path checks the two heap integers before projecting signed words and
  trying mixed floating-point conversion. Failure of that conversion
  preserves the pending exception. In-place dispatch can enter the shared
  scalar path only after checking both operands. Subclass, set, repetition
  and sequence callbacks retain their original order.
- `Bitwise` gives And, Or and Xor one operation for primitive and
  arbitrary-precision values. Two Boolean operands retain the Boolean
  result class. The high bits of each signed word repeat its sign bit.
  Applying a bitwise operation to those repeated bits repeats the sign
  bit of the machine result. Thus the signed result already fits i64,
  including when it exceeds the inline range. Box the result once. The
  former code promoted both operands and repeated the operation.
- `RichCompareOp` is the existing CPython ordinal and sequence comparison
  operation. Its layout-independent kernel moved from the object model
  into the scalar leaf. This preserves pin and callback ownership in the
  host. The C API, runtime, constant evaluator, reference and interpreting
  builder use its six predicates. The two machine predicate enums are gone.
  Integer builders compare signed words. Floating builders select ordered
  predicates except for Ne, which also accepts an unordered pair. A declined
  slot still proceeds to reflection. Only the runtime needs a diagnostic
  spelling, now obtained through its existing `NameId` conversion.
- A dependency-free leaf lets the IR use the operation without reading
  target layout or importing the runtime. Putting it beside `WordBuilder`
  would make layout changes invalidate the IR. The measured maximum
  downstream cone stayed at 30. Sharing comparison with the C API raises
  the leaf's own count from 9 to 16. A change in scalar arithmetic can thus
  invalidate more consumers. A separate comparison crate would isolate
  arithmetic edits but add another build unit. Keep the common leaf until
  matched edit receipts show the added invalidations dominate. No measured
  improvement in compiler wall time or binary size follows from these counts.
- The existing expansion still owns control flow. First-match lazy tests
  preserve the trial's cost bound. A memoized decision tree needs the
  HF-1122 census first. The runtime owns bigint precedence, subclass and
  reflected calls, allocation, object identity, exceptions and finalizers.
  These are effect boundaries. An eventual test host must bind a typed
  runtime entry, keep handles alive across callbacks and compare the
  ordered effects, pending exception and exit as well as the value.
  Simulating callbacks with an immutable map would miss the reviewed bugs.
- `molt_passes::tir::semantics` now owns the former private SCCP immutable
  evaluator. SCCP owns reachability, joins and materialization. The
  `cfg(test)` reference reads the same literal, truth, builtin and operation
  evaluators. The production pass manager instantiates an empty observer.
  It has no evaluator switch, process launch or executable fallback.

This realizes the common arithmetic **leaf** of the four-instance design.
The complete staged body, abstract product lattice, symbolic instance and
mechanically derived per-operation documentation remain open. No op should
be counted as fully derived just because its numeric leaf is shared.

#### Text and the execution boundary

`molt_ir::tir::serialize::{print_function_text, parse_function_text}` use
the cache artifact's sorted maps, typed payloads, integer float bits and
local symbol relocations. JSON costs more space than MessagePack but gives
editable fixtures without a second grammar. The compact diagnostic
`print_function` omits facts and cannot be parsed losslessly. Reformatting
or rebinding a function id preserves canonical text when the symbol stays
the same. Unresolved callees, bad relocations and malformed SSA refuse
entry. See the signed-zero function in `semantics/reference.rs` for a
complete text pass test and an injected wrong answer.

A verified borrow admits the graph and exception regions once per phase.
Mutation ends the borrow. An execution frame reuses its sparse register
map and operand vector across inputs. Each invocation clears all bindings.
Allocation follows visited definitions, independent of the largest id in
an edited file. Parallel edge arguments are read before any
are rebound. Fuel charges blocks and instructions. Exact observations distinguish
types and float bits, including negative zero. Return, branch, conditional
branch and integer switch execute. Unsupported instructions, state dispatch,
unwind, unreachable, missing values and budget exhaustion fail validation.
Two refusals cannot establish equivalence.

The generated domain covers +, −, ×, true and floor division, remainder,
six comparisons, three bitwise operations, two shifts and three augmented
assignments. A rebinding function returns the old truth, the new value, its
truth and the negation of that truth. This detects a stale predicate across
a join even when the arithmetic result is correct. Another function
branches on the comparison and passes the two source values to the
join in opposite orders. The predicate and both values escape in a tuple.
These functions exercise real late expansion, including boxed tag tests, unboxing, conversions, checked
results and actual numeric runtime callees recovered from typed generated
entries. Other partial rules include immutable tuples, strings, truth,
identity where class suffices, unary operations and exact builtin folds.
This is bounded evidence. Arbitrary precision, exact mixed comparisons
outside the representable range, mutation, general calls, generators and
general exceptional exits need additional execution support. Instruction
differentials exercise selected primitives separately. Whole programs check
the two host backends and linked Wasm on generated inputs. Coverage of arbitrary machine
functions and every possible pass configuration remains open.

#### Replay and failure isolation

An existing pass test can capture `Observations::new(&body, &inputs, expression)`,
apply its transformation and call `before.check(phase, &body)`. The TIR
test module owns this API. It retains only the baseline answers. The branch
test now returns different values on its two edges. The boxed-add test
uses the same function fixture as the generator. The observer visits
mutations even if a pass forgets to report a change. The typed observation
point identifies the pass position within a specific
pipeline, optional snapshot restoration, late stage, cleanup or exit.
Repeated passes can share a name. The name is only a diagnostic.

On a wrong answer, replay the earliest discrepancy for that input. Try
deleting each instruction in stable block order. Also try replacing all
uses of its sole result with a same-typed operand, including uses on
edges. Every accepted change removes an instruction. Recheck the proposed
graph and replay the same target plan. Require the original input and
answer, first failing point and observed wrong answer. A verifier rejection,
a refusal or a panic cannot justify a reduction. The report includes
the reduced function in the editable cache format. The signed-zero case
injects a sign loss and checks that replay after a text round trip keeps
that error, refuses a different pass position and discards a redundant
positive sign. This is a local minimum over the tried edits.

The judge executes the supplied TIR directly. Its scalar transformation
test used to project through SimpleIR to check transport aliases and
operand order. Wire tests belong to the transport itself. An immutable
result follows the SSA operand identified by `TirOp::copy_value_source`. The
registry's explicit no-heap move classification replaces a repeated
list of five operation kinds in that query. A different Copy can still
denote an arbitrary runtime operation. Forwarding a value grants no
permission to erase a store. The copy propagation pass separately
checks provenance, custody and observable metadata. Operand-only scalar and checked
operations obtain wire identity from the registry. The transport's Lshift
and Rshift remain distinct from Shl and Shr, as required by its readers.
The text and binary readers reject counters that would let a subsequent
pass reuse a live id. The canonicality test also compares binary bytes
after a text round trip with a NaN payload and reordered name tables.

Only the test target depends on the ABI's generated builtin exception
type. It compiles the runtime's existing generated numeric source as a
declared input. Executing a slow arm uses its actual integer divmod rule
so that a difference from the IR folder is observable. Concrete execution
uses the runtime's float correction while SCCP declines a cross-target
promise. Moving the generated
module wholesale to the leaf failed because it also owns error contexts
returning `BuiltinExc`. Splitting pure divmod from the generated error policy
at the generator would retire the remaining IR integer correction without
making the compiler depend on object layout.
The inline overflow decision uses interval transfer on generated payload
bounds. The checked instruction type is shared with machine selection.

The generator excludes invalid operand types and bounds shifts and
products so successful results fit the execution domain. Comparisons also
take NaN and signed infinities. Only a Boolean result crosses the oracle
boundary on these inputs. For each operator
it orders all admissible pairs by total Python source length. A first
divergence at a phase is minimal in operand spelling for that operator
and this finite domain. Unhandled division by zero and negative shifts
have distinct outcomes. An exception with a local continuation refuses
validation until the observer can execute the handler. Exception messages
and tracebacks are outside this comparison.

To replay in a provisioned Linux farm command with an empty scratch
directory in `$scratch`, use the test binary's plain output. The same
Python functions can be compiled as an application. Compare the full
output with `python.out` as well as requiring successful exit. The index
and operands on each line identify the witness even if a compiler erases
an assertion.

```bash
set -eu
cargo test --locked --profile dev-fast -p molt-passes --lib \
  tir::semantics::reference::generated_scalar_translation \
  -- --nocapture --test-threads=1 > "$scratch/cases.log"
sed -n 's/^.*PY> //p' "$scratch/cases.log" > "$scratch/cases.py"
test -s "$scratch/cases.py"
oracle=$(uv python find --managed-python 3.15.2)
"$oracle" -I -S -B "$scratch/cases.py" > "$scratch/python.out"
test -s "$scratch/python.out"
```

#### Beyond immutable observations

The runtime test host uses the real isolate. Linking it into the normal
pass library would join the compiler and runtime dependency graphs. Keep
the host in a test target that can already own an attached runtime. The
stepper must borrow an isolate for the lifetime of its handles. Bind
`RuntimeFn` through the ABI generator's typed callable and context facts,
with arguments in the entry's physical order. An address without that
signature cannot be called. Do not infer the callee from the expected
expansion or turn arbitrary runtime addresses into Rust function pointers.
For mixed machine helpers the import declares each argument in `word_params`.
An owned result follows the normal call protocol. A raw result requires
`raw_result` to distinguish an integer predicate from a discarded status.
Only borrowed objects and exact integer words are admissible. The generated
binding checks arity and converts a zero or one predicate to a TIR integer
without adopting a reference. Other raw helpers remain unavailable.

The `CallMethod` row owns the seven exact bound builtin method hints.
Ingestion and wire emission read the generated mapping. Verification
and replay use the same typed target and arity. The first word is the
bound method object. Only the runtime helper extracts its receiver.
Without a selected helper the same generated bound method role names
a positional call. The binder receives the callable followed by the
arguments. The shared classification also identifies temporary call
results before final drop placement. A selected helper without an
executable ABI remains a refusal.
The ABI manifest owns each helper's borrowed object operands and
owned result. The judge uses the generated attached entry, so agreement
cannot rule out a defect in the helper. A different target, arity or
ownership contract must fail admission.

At 475212f792 the first five distinct stops across the sample, full
run and earlier replay reached list append, dictionary get and string
prefix testing. Examples are `stdlib/copy_protocol.py`,
`stdlib/statistics_mean_stdev_basic.py` and `basic/find_attr.py`.
These executions do not establish behavior for all seven members.

The `CodeIs` primitive reads the live function entry. Document functions
share a trampoline, so both this comparison and callback dispatch resolve
the current code object's slot to a document function ID. A missing binding
refuses execution. A native builtin has a different entry.
A boxed call returning `poll_result` yields the pending immediate or an
owned ready result. Only `runtime_poll` entries take a frame address and
are excluded from the generated object-call targets for that reason. The
`IsPending` primitive compares the word with the ABI sentinel. A compiled activation owns its source location and binding homes. The
judge uses its linked record even while an inline class body has another
record on top. Writing the enclosing location into the class record lost
the class traceback after frame location placement. CPython and native
both kept the second traceback frame for a class body evaluating `1 // 0`.
An explicit raise in the class body was the unaffected control.

Taking a local suspends its borrowed views. Only the owned result of
that take can restore the original publication to the same slot. A view
still checks that the slot holds its original word. A fresh store of an
equal word cannot restore the publication. Returning the owned result
ends its link to that frame.

The `TaskWait` primitive lends the current poll frame and a pollable
child to the runtime scheduler. A missing frame or invalid child refuses
execution. The `raw_attribute_targets` rows join each cached
attribute access to its typed runtime entry. Both consumers use the same
borrowed UTF-8 name and site. The ABI
generator checks the machine signature and owned result.
Binary owned
selections declare `select_right_when_truthy`. Native lowering and reference
execution use the same generated pair of operand indices. Both test operand
zero once and retain only the selected result.

Each comparison needs two fresh executions constructed from one input
graph. Preserve shared references inside a graph, including the case
where two different parameters point to the same list. Compare identity
by a correspondence on objects reachable from arguments, result and
observable events. A pointer in one isolate cannot name an object in
the other. Capture the order of callbacks, writes, output, finalization
and exception transitions. Observe frame state at a callback. A result
comparison alone would accept the reviewed return through finally even
if it released the old result early. Testing the operation on immutable
copies would miss the mutation through the globals dictionary.

The unhandled numeric exit today is a terminal observation. To execute
handlers, move the pending error, traceback and saved continuation
together at the modeled exception edge. A callback can re-enter before
the next instruction. Suspend and resume must carry the same state and
the current ownership obligations. A bounded run that cannot resolve a
callback or resume has no answer. The existing Quint control-flow and
exception models are suitable for exploring that protocol once these
edges are executable. The scalar interval claim belongs in Lean.

Further reduction can remove whole blocks and dependent definitions,
simplify literals and shrink branch arguments together. The existing
`tools/fuzz_compiler_shrink.py` removes top-level Python statements and
preserves a broad failure category. It cannot identify an SSA use or
reproduce a particular transformation. Python reduction needs to
preserve the module boundary and binding environment. One discrepancy
surfaced in an isolated experiment whose input differed from the mixed
batch. Keep that distinction observable during reduction.

#### Evidence and donor decisions, 2026-12-11

On molt-linux aarch64 with the development profile, the scalar libtest
took 56.9 ms for 2,047 inputs and 357 late instructions on the trunk-based
candidate. Batched assertions took 22 ms in uv-managed CPython 3.15.2
with `-I -S -B`. The earlier front-half-unit experiment took 52.3 and
20 ms respectively. These times exclude compilation (26.64 s for the
trunk-based passes test build).

The historical second corpus ran both target plans and the then-active SimpleIR round trip. In
a 2,574-case run both standalone dev builds reproduced every line of the
CPython output. Cranelift took 150.901 s to build and 122 ms to run. LLVM
took 134.225 s and 97 ms. These build times include rebuilding the compiler
to establish source provenance. Even at this size the main cost of a
fresh differential is preparing the executables. Keep one invocation per
batch. The expanded domain with numeric exceptions ran 3,345 inputs in
133.7 ms in Rust and 21 ms in CPython. Both standalone binaries matched
all 3,345 CPython lines. Build and execution took 132.331 s and 215 ms for
Cranelift and 93.658 s and 106 ms for LLVM. A linked wasm32-wasip1
build took 207.987 s. The Node shim reproduced the same 3,345 lines
in 449 ms. The interpreter reached 27 of 158 opcode kinds on the late
paths, counting calls by their executed opcode. Dynamic coverage leaves
completeness of the operation definitions open.

After adding rebinding, the 4,026 generated cases took 144.4 ms. Each
of the three executable targets agreed with all 4,076 CPython output
lines including 50 from a separate 25-pair arithmetic check with heap
integers. The Boolean bitwise and nonfinite comparison inputs bring the
total to 4,776 cases in 218.2 ms and 486 late instructions. The additional
executed operations were Bool, Not, IsBoolWord, UnboxBoolWord and
BuildTuple, reaching 32 kinds. CPython took 37 ms with 75 additional
output lines from arithmetic and bitwise checks on larger inputs. The
three executable targets each matched all 4,851 lines. Cranelift took
141.720 s to build and 215 ms to run. LLVM took 84.951 s and 155 ms.
Linked Wasm took 52.705 s and 504 ms. These are single runs on different
batches. They establish feasibility and coverage, with no matched speed
ratio.

The six diamonds added 2,166 input observations, taking the total to
6,942 and the late instruction count to 696. They exercise new paths
within the same 32 kinds. On the pass test build the translation check
took 367.5 ms, including source emission. The isolated CPython check took
88 ms. Its stdout had one line per case.

On 12 December 2026 the Linux AArch64 run dbf673ff checked tree
0beacfa948a8 against aece000282. Cranelift dev matched all 6,942
CPython 3.15.2 output lines. The earlier scalar migration alone had
slowed bench_sum from 226 to 246 ms on a separate run. A guarded
integer intermediate was being boxed again inside a loop in a cold
module. Preserve the exact full-width result across one materialization
only. Two boxes could expose different identities. Negating the minimum
inline payload for checked subtraction also needs a full-width result.

Across 20 interleaved executions per variant, bench_sum median wall time
fell from 206.787 to 40.697 ms and CPU time from 200.073 to 39.531 ms.
The held-out bench_float wall medians were 18.266 and 18.877 ms with
overlapping ranges, and CPU medians were 17.840 and 18.431 ms.
These are native execution observations for the combined change.
They do not establish a compiler throughput gain or target parity.

Running the pinned CPython batch continuously is a separate obligation
from running the Rust test. A warmed compiler
built each isolated imported-module witness in 2.7–4.3 s. Those product
failures involve callbacks, frame and exception state outside this scalar
domain. They cannot be credited to scalar pass validation.

The `fuzz-environment-20261210` history was already reachable. The existing
`fuzz_tir_passes` targets structural panics on arbitrary graphs and checks
representation facts. Such graphs lack a defined Python observation.
Reuse the real pass manager and the backend's existing differential builder.
The trial above is design evidence. Its duplicate scratch expansion stays
out of the product. Lean is appropriate for the signed inline interval and
overflow counterexample in `Runtime/WasmNative.lean`. A proof of a pure
bound does not need a second transition system in Quint. A future effect
model should exercise re-entry and exception ownership before abstracting
those protocols. The new Lean statements await execution in a Lean cell.

#### Scaling the reference into the test oracle (design, 2026-12-13)

Status: ruled 2026-12-13 (decisions at the end). On 2026-12-07 the owner approved a
small reference interpreter in Rust as a test oracle only. It never ships and
never serves as a product fallback. This section scales the existing
`cfg(test)` reference above into that oracle. It adds no second executor and
no second semantics. It settles where op meaning comes from, how the runtime
enters, the scope and refusals, the three clients, the share of differential
programs the oracle can check without a backend, what it deletes, and the
landable slices.

**Where op meaning comes from.** The registry has 158 opcodes. Only 22
(14%) have a late-TIR body today: the 21 rows of
`fast_path_expansion_rules` with fast arms, plus the guarded `Call`.
Another 30 (19%) are pure total primitives that every backend lowers
(constants, box and unbox, tag tests, `Is`, `IntToFloat`, `FloatSqrt`).
The other 106 (67%) have no TIR body. Their meaning is their runtime
entry: 66 may call Python and 40 touch heap, frame or state without
calling Python. Generating an interpreter from `op_kinds.toml` would
have nothing to generate from for those 106. The registry holds
signatures and effects, not behaviour. So the oracle interprets
primitives only. It expands each op through its one late body, and it
calls the op's real runtime entry for everything else. It adds no
semantics of its own. **The oracle judges passes. CPython judges
semantics.** Its coverage of op meaning grows only as HF-1080 moves
meaning into bodies. The baseline to move is 22 bodies, 30 primitives
and 106 runtime entries. Each op that gains a late body leaves the
runtime column without a change to the oracle. The census command is
the opcode classifier in the evidence note below.

**The runtime.** Call the real Rust runtime in process. A modeled core
would be a second semantics for 106 opcodes, the drift HF-1080 removes.
The cost is trust: a runtime defect is shared by the oracle and the
product, so the oracle cannot find it. That split is correct. The oracle
judges passes, and CPython judges semantics. Speed: a step is a Rust
call, and the 2026-12-11 batch ran 6,942 observations in 367.5 ms. The
same check through a backend costs 85–150 s of build per batch. No crate
links `molt-runtime` beside a TIR stepper today. `molt-passes` links only
the generated numeric source, and `molt-jit` links `molt-runtime-core`.
The host lives in one test-only crate that depends on `molt-passes` and
the `molt-runtime` rlib. It binds each `RuntimeFn` through the ABI
generator's typed signature, as "Beyond immutable observations" requires.
Its end: it stays while pass tests exist and is deleted with the last
one. Its bound: no product crate may depend on it. `runtime/crate_graph.toml`
is the authority. Today it declares layers and edges, but no crate that
nothing may depend on. Slice 2 adds that declaration and its check to the
existing crate-graph audit, so a product edge into the host fails there.

**Scope.** The oracle executes late TIR, after `fast_path_expansion` and
before codegen. That is the last body every backend shares. Earlier
phases execute when the op either has a body or a runtime entry. An op
with neither (state-machine control, `ScfFor`, `ScfIf`, `ScfWhile` before
lowering, frame splicing) refuses at that phase. A refusal is a typed
value: phase, op, opcode and reason. It is never a pass. Two refusals
never establish equivalence. Pure scalar execution needs no process inputs. Program
replay starts a cold runtime per observation and admits the same explicit
capability grants as the native guest. The differential entry supplies the
hash seed, executable, arguments, module roots and declared environment
changes. Only declared changes travel in the request. The runtime owns
them through shutdown and restores prior values, including absence, before
the next observation. Changing the time zone requires refreshing the
platform's local time conversion state on both transitions. Wall time,
entropy and external state can still affect a guest. A mismatch on an
uncontrolled input requires investigation before attribution.
One Linux stream at `d49238bee9` agreed with native and CPython 3.15 on
all five environment witnesses. The symbol hash and time-zone constants
for Kolkata, St Johns, Sydney and UTC required no output normalization.

A runtime worker borrows its observation from the admitted runtime
origin through worker cleanup. Shared threads use their call lifetime.
Joined services use the retained service lifetime, including finalizers
in TLS teardown. At `abf7a1cfd6` the shared thread cases ran but
`asyncio_idle_wait_threadsafe_wakeups.py` and
`asyncio_to_thread_propagation.py` still reached an unattached callback.
At `6f92912342`, eleven of twelve further worker replays agreed.
The remaining program, `threading_timeout_protocol.py`, also invokes
ThreadPoolExecutor. Service workers enter through `run_runtime_worker`.
Each thread has its own callback stack, entry count and
diagnostic site. Function admission, literal and namespace cells, method
sites, task identities, allocation obligations and the fuel budget belong
to the whole observation. The owner revokes access and drains readers
before it consumes the read set or returns the module to the next pass.
An unattached callback remains a counted refusal. The comparison applies
only to the observed schedule. It establishes nothing about other
interleavings.

**Client 1, pass-level text tests.** A fixture is a canonical function
text (HF-1069), inputs and expected observations. The test runs one
pass, then checks two things. The pass changed the body (it fired), and
the observations still match. The first use is the HF-204 length-writer
witness. It covers a loop with `list.append` in its body, its control
loop without the writer, and a fired assertion for `iter_devirt`, `bce`
and `range_devirt`. Today all three passes fire in 0 functions of the
four census programs, and no test notices. Cost: list ops need the
runtime host, so the executed half waits for slice 2. The fired half
and the text fixtures land in slice 1.

**Client 2, translation validation per pass.** Run the observer at every
pass position, as `Observations::check` already does. It locates the
first pass that changed an answer. It would have shown nothing for the
dead loop passes. A pass that never fires leaves the body unchanged, and
an unchanged body always validates. Only the fired assertion and a
per-pass firing count over the corpus catch a dead pass. Translation
validation catches a pass that fires wrongly. HF-204 is that class: a
length read once where CPython reads it each step. Alive2 found 47 LLVM
bugs by running over LLVM's existing unit tests. The cheap first use
here is the same: run the observer over the existing pass tests.

**Client 3, differential semantics without codegen and link.** The front
end lowers a program to late TIR. The oracle runs it with the real
runtime, and its stdout is compared with pinned CPython `-I -S -B`. The
program never reaches a backend or a linker. The census below gives the
share of programs in scope.

**The number.** I classified the 3,442 top-level programs under
`tests/differential` by reading each AST, with uv CPython `-I` and
nothing executed. The real collector,
`tools/compat/test_policy.py::collect_test_files`, selects 3,471 on the
same tree. The `stdlib/TESTS.txt` manifest adds 29 programs from
subdirectories. The 3,320 figure comes from the 2026-12-13 native
control run on fixtures from 64d9a0b46b, whose tree held 3,444
top-level programs. That run selected a subset. The 134 entries of
`tools/suite_honesty/differential_expectations.json` and 16
`expect_fail` headers would explain about 150 of the 153-program gap.
I did not verify that against the run's selection. First match wins:

| Class | Programs | Share | Rule |
|---|---:|---:|---|
| Interpreter, builtins only | 743 | 21.6% | No import except `typing`, `dataclasses`, `enum`, `abc` |
| Interpreter, pure stdlib | 295 | 8.6% | Imports only modules with no process work (`math`, `itertools`, `json`, `decimal`, …) |
| Needs a backend | 356 | 10.3% | `gc`, `weakref`, `sys` sizes and limits, `id`, `hash`, `memoryview`, `inspect`, the `memory` directories |
| Needs the linked program | 2,048 | 59.5% | `MOLT_ENV` capabilities (508), `importlib` (742), `asyncio` (180), files, `sys.modules`, sibling modules |

The oracle covers 1,038 programs (30.2%). If `import builtins` and plain
`import sys` move into scope, it covers 1,099 (31.9%). Every class still
needs the runtime host, because `print` and every container op are
runtime entries. Farm time: native differentials took 832.8 s in one
landing. If time scales with program count, the oracle removes 251–266 s
of that per landing. Against the 91.2 gate-hours per 30 days, the upper
bound is 27.5–29.1 hours, if every gate-hour were differential time.
Slice 3 measures the real share and the cost of the late-TIR dump that
replaces codegen and link.

The linked class needs few distinct builds. Its 2,048 programs import
393 distinct stdlib module sets, and 278 sets have one program. Keyed
also by `MOLT_ENV` and a program's own package, they need 467 builds.
If programs with the same key link into one binary, 467 binaries
replace 2,048, which is 4.4 times fewer. The largest groups hold 698,
150 and 135 programs. Each program still needs its own entry with fresh
module state, exit status and stderr inside the shared binary. The
census script is the third in the evidence note.

**What it deletes, and what stays.** The oracle deletes these:

- The hand-built `TirFunction` builders in the `iter_devirt`, `bce` and
  `range_devirt` tests (2,492 lines). Text fixtures replace them.
- `numeric_entry` and the `CallRuntime` arms in `semantics/reference.rs`.
  They map a runtime callee back to an opcode, and the real entry
  replaces them.
- The per-landing native build and run of the 1,038 in-scope programs,
  except where the keyed result table has no entry.
- The statement-level shrinker in `tools/fuzz_compiler_shrink.py` (110
  lines). It cannot name an SSA use, and the SSA reducer above replaces
  it.

These stay as backend cells:

- The 356 backend programs.
- The 2,048 linked programs.
- The backend result of each in-scope program on each shipped target,
  read from the keyed table, because the oracle never checks instruction
  selection.
- The instruction differentials.
- `fuzz_tir_passes`, which owns structural panics on arbitrary graphs.

**Slices.** Each slice lands alone. Each names its proof and its
deletion.

1. **Text fixtures and fired assertions** (days). The first commit makes
   pass identity a closed type. Today a pass is a `&'static str` in
   `FnPass`, `PassStats` and the pass-delta JSONL. One registry generates
   `PassId` for Rust and for the build-record schema enum. The fired bit
   comes from each pass's `PassStats` per function. That one source
   feeds the per-function JSONL, the program-level `passes_fired` field
   and the incidence matrix. The program digest lands beside it. Then convert the three loop
   passes' tests to canonical text fixtures, with a fired assertion on
   each. Add the length-writer witness and control as text. Execution
   stays in the existing scalar domain, and list ops refuse with a typed
   reason. Proof: a fixture in the front end's real for-loop shape
   (`copy origin=iter`, then `iter_next_unboxed` after the header) fails
   the fired assertion on main, and stays red with its ledger row until
   recognition is fixed. The canonical `GetIter` fixture passes.
   Deletion: the 2,492 builder lines, net of fixtures, and every pass
   test the matrix shows redundant.
2. **The runtime host.** Add a test-only crate linking `molt-runtime`.
   Bind `RuntimeFn` through typed ABI signatures, with one isolate per
   execution and the object correspondence from "Beyond immutable
   observations". Proof: the length-writer witness executes, and an
   injected cached length is found at `iter_devirt`. Deletion:
   `numeric_entry` and the reverse-mapped arms.
3. **Differential semantics on the in-scope corpus.** Each landing
   reads each program's late-TIR digest. Where it changed, the landing
   runs the oracle at every pass position against the CPython output
   already pinned. A
   program's backend result is a keyed fact: late-TIR digest, backend,
   link and runtime identity, and cell (owner approval, 2026-12-13). Whoever runs
   the program writes it, and the landing reads it. Worker B builds that
   table; this design reads it and adds no second one. The landing runs
   a backend only for a key with no entry. No time trigger runs anything.
   Proof: agreement with the native lane on the same tree, and every
   disagreement classified. Deletion: the per-landing native build of
   in-scope programs whose key already has a result.
4. **Generators.** Valid-TIR generation reads the verifier and the
   generated signature tables, so it emits only verifier-admitted
   functions. Subset-Python generation reads the front end's generated
   admission tables (`frontend_lowering_kind` and its siblings in
   `op_kinds.toml`), with `verified_subset_contract.md` as the authority.
   It never reads a hand list. Both feed the oracle and the existing
   reducer. Proof: a seeded pass bug is found and reduced. Deletion:
   `fuzz_compiler_shrink.py`. The rest of the 2,865-line Python fuzz
   stack retires when the Rust generator matches its coverage, by owner
   ruling.

**The incidence matrix.** The fired bit per pass, function and program
is a 0/1 matrix `M[pass, (program, function)]`. About 52 passes run in
the pipeline today. A zero row is a dead pass; the census found three.
Two programs with the same fired set add no pass coverage to each
other. The smallest program set that exercises every live pass is a set
cover. Greedy cover stays within `ln d + 1` of the optimum, where `d` is
the largest fired set. With about 52 passes, an exact integer program
over 3,471 programs is also cheap, so take the exact answer. The matrix
is a product of slice 1. What it may delete differs by suite:

- Pass tests exist to exercise one pass. A pass test whose fixture
  fires the same set as another fixture, and checks no other
  observation, is redundant. The matrix names it, and the slice deletes
  it.
- Differential programs check semantics, not passes. A fired set never
  justifies deleting one. The matrix selects instead. When a change
  touches pass `P`, only programs with a 1 in row `P` need the oracle
  for that pass's claim.

I found prior art for selection by changed code (RTS++, by Fu,
Misailovic and Gligoric, for C++ through LLVM), for set-cover suite
minimization (Harrold, Gupta and Soffa), and for fuzzing guided by
optimization paths (OptFuzz, USENIX Security 2024; WhiteFox). I found no
published test selection or suite reduction keyed on which optimization
pass fired. Three generic searches are not proof that none exists.

**Bodies as the end state.** The north-star count is ops with a
late-TIR body: 22 of 158 today. Each body serves three roles at once:

- what the oracle runs;
- what passes inline;
- what a solver can check a rewrite against.

The prior work bounds where Molt need not:

- weval (Fallin and Bernstein, arXiv 2411.10559, PLDI 2025) applies the
  first Futamura projection ahead of time. It derives compiled code from
  an interpreter, one source of truth, with 2.17 times on SpiderMonkey's
  interpreter tier. Truffle does the same at run time. Molt's bodies are
  that single source already, and the oracle is their interpreter.
- Crocus ("Lightweight, Modular Verification for WebAssembly-to-Native
  Instruction Selection", VanHattum, Pardeshi, Fallin, Sampson, Brown;
  ASPLOS 2024, doi 10.1145/3617232.3624862) verifies Cranelift ISLE
  lowering rules with SMT. Every ISLE term needs a hand-written
  specification. Molt's specification is the body itself, so no second
  specification exists to drift. Arrival (OOPSLA 2025) extends it to
  nearly all AArch64 rules reachable from Wasm core.
- Alive2 bounds loops and memory, and avoids false alarms.
- First-Class Verification Dialects for MLIR (Fehr, Fan, Pompougnac,
  Regehr, Grosser; PLDI 2025) gives five dialects semantics as dialects,
  and found five upstream miscompilations.
- Trivet (arXiv 2609.19583) checks LLVM rewrites in Lean with LLM-written
  proofs. It covers symbolic bit widths and loops beyond Alive2's reach,
  and the Lean kernel checks every verdict.

What a closed, typed world lets Molt check exactly:

- Python integers are unbounded, so integer rewrites hold over the
  integers, with no bit-width bound.
- Whole-program reachability names every callee, so no call is a havoc.
- Exact class facts remove dynamic dispatch from the checked region.

A rewrite is exact only when every op it touches has a body. The 106
runtime-entry ops stay uninterpreted functions, with the registry's
effects. The named end state: symbolic validation of each rewrite rule
against the op bodies it touches, by the abstract instance of the same
body. The first small step is
`value_range_const_fold_rules` for Add, Sub and Mul. Check them against
the `molt-scalar` kernel over all i64 inputs, using the Lean statements
already written for `Runtime/WasmNative.lean` once a Lean cell runs
them. Each new body widens the region where validation is exact.

**Program digest and early cutoff.** Slice 1 makes the pass manager emit
two facts per build:

- A per-pass fired bit per function.
- One program digest over the canonical post-pass TIR.

Both go through the existing build-record schema. Worker B owns the
consumer: keyed test results with early cutoff and blast radius.

**Keyed results (built 2026-12-14).** One format, one writer, one
reader; `tools/keyed_results.py` owns the key.

- **Format.** The backend rows the differential harness already appends
  to `MOLT_DIFF_RESULTS_JSONL`, the file `check_suite_honesty.py` reads.
  A row gains its build identity and `key`. No second table exists.
- **Writer.** Whoever runs a program writes the row. The native lane
  builds with `--json`. The payload's `observed_toolchain` carries the
  emission origin's late-TIR digest, the runtime content identity and the
  native link fingerprint. The linker already binds its command, tools,
  objects, runtime and extensions to that digest. The optional reproducer
  was absent on 2,611 of 2,611 measured builds. Hashing its JSON null
  gave every link the same identity. Those keys cannot authorize reuse.
  A build-record hit replays the same payload
  from `result_json`. The key is the SHA-256 of the program's source
  bytes and root-relative path, the late-TIR digest, the runtime and link
  identities, the host class and the cell (backend, target Python, build
  and stdlib profiles). A missing TIR, runtime or link digest leaves the row
  unkeyed, a named loss, never a guessed key.
- **Reader.** The landing compares the candidate's keyed rows with the
  base's: no key that passes on base may fail on the candidate, and an
  expected-failure pin holds only for a program that fails on base.
  The changed-program gate keeps its JSONL beside the passing attempt's
  stdout, including cache hits. The post-submit lease atomically replaces
  `keyed-native.jsonl` in the checkout's shared integration evidence. It
  admits the recursive inventory's programs, excludes support modules,
  verifies the supplied keys, and requires one outcome per live program.
  It retains at most one native backend row per program. Replacement must
  preserve every live passing program. Removing a program ends its row.
  Landing reads the exact upstream commit for pins and raw non-passes.
  Missing evidence cannot authorize a pin. A new base needs a new run.
  A full farm proof and hosted retirement remain open.
  `python tools/keyed_results.py RESULTS` prints the keyed, must-pass and
  failing counts; `--base BASE_RESULTS` adds the landing rule.
- **Known limit.** 909055747 took checkout and toolchain paths out of the
  digest, but the program's own absolute path is still inside it, so an
  in-tree program gets a different digest per worktree. Until that ends,
  a key is valid only on the host class that wrote it, and the key carries
  that class. Every program carries its path in code objects. Make program
  paths relocatable under [spec 0025 §2.3](../../spec/areas/core/0025_REPRODUCIBLE_AND_DETERMINISTIC_MODE.md#23-build-path-independence).
  Bind the logical path to the program root at link time so that `co_filename`, `__file__`,
  import origins and tracebacks agree. Require a two-checkout comparison
  before removing the path restriction on reuse.
- **No time trigger.** A run writes rows; nothing runs on a schedule.

For "same digest implies the same program behaviour on a given backend
and runtime" to hold, the digest covers:

- The canonical HF-1069 bytes of every reached function after the last
  pass. That includes the facts lowering reads: representation, proofs,
  inline-int marks and exception regions.
- The source-site rows, because tracebacks and line numbers are
  observable.
- The constant pool, class and object layouts, module and global slot
  tables, module initialization order and the entry function.
- Each runtime entry by its typed `RuntimeFn` id, plus the runtime ABI
  revision.
- The target plan that late expansion read. Its effect is already in
  the bytes, and its id makes that explicit.

It holds no pointer, address, path, time or host name. Two runs on any
hosts give the same bytes.

The digest does not cover these, and each is a separate key part:

- The backend and its options, which select instructions after late TIR.
- Link inputs: the runtime archive identity, C extensions and linker.
- The runtime build.
- The execution environment: argv, environment, stdin and capabilities.

Link inputs stay out of the digest, so the digest means "same TIR"
exactly. The oracle reads only TIR. A runtime rebuild or a linker change
must invalidate backend results, but not oracle results. If link inputs
were in the digest, every runtime edit would discard every oracle
result.

The oracle and the cache compose:

- Unchanged digest: skip the oracle and the backend.
- Changed digest: run the oracle first. Run a backend only when its key
  (digest, backend, link and runtime identity, cell) has no result.

**What slice 1 wires.** One carrier takes both facts from the
backend to the build record: `late_tir` in the backend emission origin
(`molt.backend-emission-origin.v2`). The daemon job cache, the CLI's
artifact-sync state and the application archive plan record (v3) keep
the origin with the bytes, so each hit returns the facts of the run that
emitted them. The native link success reports them, and the record
stores them as `BuildRecord.late_tir`, with `PassId` imported from
`runtime/pass_registry.toml`.

- The digest is SHA-256 over the final rows in row order: a body's
  HF-1069 wire (streamed, or a cached terminal body's wire digest, the
  same SHA-256), an extern's name and signature, each compiled-entry
  role, the target plan, the module registry and the program-slot
  bindings.
- `passes_fired` is the union of `PassRun::fired` over the per-function
  pipeline. Each pipeline-cache entry ends with its function's fired set
  (8 bytes, semantic epoch v6), so a hit keeps it. Split re-runs add
  theirs.

Open losses, each a source not yet wired, never a claim that nothing
fired. They are the next slice's work list, owner Worker C, in this order:

1. **Host paths (closed 2026-12-14).** Toolchain modules report
   `/__molt__/...` paths (spec 0025, section 2.3), so bodies and the module
   registry name no checkout. `test_checkout_independent_objects.py` builds
   two programs from two checkout roots and asserts equal late-TIR digests
   beside equal objects. A program module keeps its absolute path, as
   CPython reports it, so a moved program has a different digest: the
   program's path is an input, the checkout's is not. Every one-shot
   backend run now reports its emission origin, as a daemon run does, so
   the digest reaches the build record on both paths.
2. **Unreported firings.** The module-phase re-optimizations, the drop
   phase and the cleanup pipeline discard their `PassRun`s.
3. **Over-approximation.** The set counts functions that dead-function
   elimination or externalization later removes.
4. **Other outputs.** The JIT path and the non-native outputs report no
   facts.

**What the fired check found on day zero.** On main 2eee884196, with the
Python front end and Cranelift, `range_devirt`, `iter_devirt` and `bce`
fire in 0 functions in four programs: bench_range_iter, bench_sum_list,
the loop witness and sqlglot (146, 146, 156 and 1,354 functions). For
`range` loops arrive already counted from the front end. The sum loop
and the comprehension arrive as carriers (`vec_sum`, `list_from_range`).
So benchmark-shaped fusions pre-empt the general passes. `iter_devirt`
misses a plain for-loop three ways. The iterator is `copy origin=iter`,
not `GetIter`. `iter_next_unboxed` sits after the loop header. The list
comes from `list_new`, not `BuildList`. No test noticed, because each
pass test builds the shape the pass expects. The table and reasons are
in [04_L4-loops.md section 10.1](04_L4-loops.md).

**The loop-pass builders became fixtures.** The 36 builder tests of the
three passes are now 46 cases in `loop_fixtures.json`, each run through
the pass's default pipeline slot. A fired case stores the slot's output
text as `after`; an unfired case must leave its input unchanged. The
slot and the direct pass call agreed on the fired bit in all 41 printed
inputs. Printing found three builders that the verifier refuses: a value
returned from a void function, a three-value return, and an exception
check with no label or source kind. The fixtures use the nearest
verifier-admitted shape. Two helper tests stay as Rust: the iterator-source
walk on cyclic operands, and its 100,000-operand chain on a 2 MiB stack.
The golden `after` text is an implementation pin; executed observations
replace it when the runtime host lands (step 2 below).

The length-writer slice (HF-204) flipped `iter_length_writer` to unfired:
`iter_devirt` refuses a loop whose body may write the list and records a
typed `LoopFactRefusal`; the control still fires. It restored the guard
case's exception edge in verifier-admitted form, an `Origin` check after
the guard index (an `Unwind` check there consumes an `Origin` source and
the region verifier refuses it). `bce_while_loop_guard_le_store_index`
is now unfired: the element store may release an object whose finalizer
writes the list. A non-escaping container fact would admit it.

**Research, 2026-12-13.** This adds to the prior-art table below, and the
queries were generic. Wasm SpecTec generates its meta-level interpreter
from one definition. That interpreter passes all applicable Wasm 2.0
tests, because Wasm has a closed specification to generate from. Molt
has one only for the 52 opcodes with a body or a primitive meaning. So
the oracle's reach grows exactly as HF-1080 moves meaning into bodies.
`cranelift-fuzzgen` compares the Cranelift interpreter with native code
and must filter legal NaN differences. The oracle compares exact float
bits, so it must name its NaN policy per op. CLIR (arXiv 2606.26977)
finds several times more Cranelift bugs than `fuzzgen` by generating
for liveness and structure. Generate programs that make passes fire,
not uniform random graphs. Alive2 bounds loops and avoids false alarms.
The oracle bounds by fuel and refuses instead of guessing. Necula's
translation validation checks each compilation, not the compiler. The
closed world and typed SSA give what LLVM lacks: whole-program
reachability, typed runtime entries and exact class facts. That is
enough to aim past input-bounded checks to symbolic validation of a
pass over the 52 opcodes with bodies. Do that by the abstract instance
of the same body, never by a second semantics.

**Decisions to rule.**

1. Owner of this design: this section, not a new foundation document.
2. Op meaning: primitives and late bodies, plus the real runtime entry
   for the other 106 opcodes. No generated or modeled semantics.
3. Host: a new test-only crate that links the `molt-runtime` rlib.
4. Scope: late TIR first, typed refusals, single-threaded, no
   capabilities.
5. Slice 3 runs in-scope programs on the oracle per landing and reads
   their backend results from Worker B's keyed table, running a backend
   only for a missing key. No nightly.
6. The fuzz generators' sources of truth: the generated verifier,
   signature and front-end admission tables.

All six were ruled yes on 2026-12-13, with ruling 5 changed as stated
and the host's end and bound added to ruling 3.

Evidence: the opcode classifier, the differential census and the
linked-module-set census are read-only scripts run on tree a8bcd34073
with uv CPython `-I`. Their
output belongs in the slice 1 receipt. No timing in this section was
re-measured.

#### Corpus lifetime and independent checks (2026-12-14)

For a repeatable development sample, pass
`--tir-reference --tir-sample --files-from <corpus>` to `tests/molt_diff.py`.
After normal discovery, rank repository-relative paths by SHA-256 within
each suite and merge by the fraction already sampled, up to 200 programs.
This keeps discovery order and prior verdicts out of selection. Report the
sample separately from the full run. On molt-linux select the
`tir.reference.sample` cell for a development change and
`tir.reference.corpus` for background measurement. Both use
`--files-from tests/differential/tir_suites.txt` and the suite-owned
discovery rules. The original 3,472 programs and the HF-829 witness
give 3,473 at `231eedf46e`. The same discovery selected 3,474 at
`475212f792`. Report the selected count on each revision.

In debug builds the pass manager checks structural validity and async
work coverage against the last checked body under the same target and
environment. Exact typed equality reuses those results. Even a pass
declared read-only with zero counters must reestablish them if it changed
the body. The observer still sees every pass boundary, including unchanged
ones. The final pipeline checks remain independent.

Use the same differential entry for three questions on a file list. It judges
the image that `molt-backend --build` makes, on native only. Summaries from
before 2026-12-31 judged the Python front end's document. Do not compare them.

* Route with `--tir-reference --tir-scope final --json-output before.json`.
  Execute the TIR that the compiler made the object from. Compare stdout,
  stderr and exit against both CPython and the compiled guest. Report a TIR
  difference, disagreement below matching TIR, or a common wrong answer.
  That last class includes shared runtime and stdlib faults. It cannot
  locate the defect uniquely. Missing executions remain unresolved.
  A TIR difference with a different compiled trace still requires the
  native comparison. Both can share a wrong prefix. In HF-1245 at
  `30e08d818e`, frontend TIR and native first differed from CPython at
  stdout byte 244 on the same memo lookup. The oracle then stopped at
  a missing private default. The fixture now iterates exposed defaults.
  Native matched CPython on
  `stdlib/statistics_full_surface_intrinsics_basic.py` while frontend
  TIR first differed at stdout byte 1,884. Neither witness first
  diverged at a later optimization pass.
  Read each target's route on its TIR output line as the program finishes.
  The JSON table collects the same routes at the end of the run.
* Name the first differing stage with `--tir-reference --tir-scope passes`
  (the default scope). Replay accepted transformations in order. A final
  observation alone cannot name the first differing pass.
  At the first failing boundary, report the first differing byte or
  length for each output stream and the exit status if different.
  A stdout mismatch previously hid any concurrent diagnostic or exit
  change. Reclaim each anonymous file range after its comparison,
  including on disagreement. Reporting stdout before stderr
  does not establish temporal order between the streams.
  On an exit mismatch, include the pending exception type seen before
  main reports it. Read stored metadata without invoking guest formatting.
  Only the observed streams and status contribute to the fingerprint.
* Check the same corpus after a change with
  `--tir-reference --tir-baseline before.json --json-output after.json`.
  Compare the SHA-256 of each length-prefixed byte stream followed by the
  exit status, per target. List changed and unresolved paths separately.
  The comparison cannot see the order between stdout and stderr or an
  unprinted finalizer.

When a copy or operation reads a stale operand, the refusal identifies
the operand position, SSA value and source of its lifetime. An expired
binding, cell, activation slot or receiver is distinct from a retired
ownership generation. A credit for matching bits is diagnostic only.
It cannot establish identity after storage reuse or renew a borrow. The
first acquisition slot of an ended generation records the operation
that withdrew the last credit, or the return or discard that consumed
it. This records the end of invocation ownership. Another owner may
still hold the object. No second log or heap read is required.

A stopped observation can bypass guest cleanup. On Unix the active
runtime must disarm the process timers it armed before it restores
default signal dispositions. A successful change to a timer and its
ownership record are serialized. A failed change preserves the previous
owner. The alarm and real interval timer APIs share one selector. An
inactive interpreter cannot cancel the active interpreter's timers
(HF-1295). A surviving module cell remains a refusal, with its registry
row and global name or function-cell index (HF-1296).

Deadline rows name the phase that stopped. A compiler deadline can
prevent TIR execution entirely. A compiled program deadline preserves
any TIR observations already made. Neither provides a backend verdict.
The judge reports its own step and callback budgets separately.
The default is 1,000,000 steps per observation. To distinguish a long
finite program from a possible stalled loop, replay the limited paths
with `--tir-steps N` (a positive 32-bit integer). Each stage starts fresh.
Calls and callbacks draw from the same allowance. The summary records
the requested allowance. Increasing it leaves the callback depth guard
and the wall deadline unchanged. A second limit is still inconclusive.

One serial stream is the default. With an explicit `--jobs N` the
differential pool schedules the selected paths across up to N workers
under the suite memory guard. The parent builds the reference executable
once. Each worker owns a judge and a batch compiler for its lifetime.
The parent checks worker closure and merges results by repository path.
If a stream closes before a reply, stop admission, drain other workers
and report the affected request as a refusal with its row and child exit
status. Unstarted paths remain `not_run`. Never reuse a broken channel.
A failed custody check remains an infrastructure failure. At `475212f792`
the Linux full run lost the stream during
`stdlib/signal_dispatch_safepoints.py`. The prior exception path bypassed
publication after 408 visible observations. The closed channel alone
does not identify a signal or attribute a defect to the program.
A single Linux stream at `f6a41c7aba` then returned three rows.
`signal_basic.py` agreed. Both `signal_dispatch_safepoints.py` and
`signal_inline_backedge.py` exhausted the step budget. The stream
survived the middle request, so this run did not exercise early closure.

The scheduled native cell reserves 8 GiB per shard through the existing
differential scheduler. On 2026-12-15 ten shards at `3e17535107` crossed
the 37.40 GiB tree limit at 37.45 GiB. The largest process reached
4.18 GiB. Allow that peak alongside one shard's share of the observed
tree (3.75 GiB), rounded up. At the same budget the scheduler admits four
shards. It can admit fewer under pressure. The stopped run retained 693
visible observations in 78.76 slot minutes. Worker output for successes
was suppressed, so this cannot establish a rate or an agreement count.
The parent now publishes the typed observation at each completion before
filtering detailed worker output. Only a closed run establishes coverage.

At `475212f792` the development sample on molt-linux admitted three
workers. A 3,600 s deadline reserved 1,500 s for the last oracle, build
and guest. Admission stopped after 187 programs. The same commit ran
only the 13 unstarted programs in a second batch. The two receipts
record 2,131.79 and 162.92 seconds respectively, excluding queue time.
This is 5.23 programs per minute or 4.68 completed comparisons per
minute. Of 200 selections, 136 agreed, 43 differed, 15 refused and
six reached limits. The runs reached 97 late opcodes. Of the refusals,
14 needed callbacks on other runtime threads and one needed a bound
dictionary method. Of the differences, 42 also matched native. The
remaining program declared a time zone missing from its replay inputs.
Both scheduled cells now use the same 8,400 s deadline inside the
9,000 s shipping budget. This preserves every per-item reservation.
The two receipts establish coverage only for their combined selection.
At `5235b01144` one four-worker Linux run admitted and reported all 200
in 2,328.08 seconds excluding queue time (5.15 programs and 4.64
comparisons per minute). The sample remained red. Of 137 agreements,
the union of reached late opcodes was 97. Of 43 differences, 42 matched
the native result and one diverged from both native and CPython on
`time_zone_constants_kolkata.py`. Fourteen worker callbacks lacked the
document, four executions exhausted fuel and two hit the callback bound.

At `02a2110afa` the Linux service-worker replay removed four missing
document refusals. The thread-safe wakeup, context propagation and
thread pool surface programs agreed with both native and CPython.
The fourth, `stdlib/threading_timeout_protocol.py`, matched native and
differed from CPython at stdout byte 70. The runtime made the same
comparison in both Molt executions. The POP3 client stopped the stream
before the timeout program ran, so only the previously unstarted program
was selected for the second receipt.

The next 400 programs at `abf7a1cfd6` on Linux used four shards and
finished in 5,122.45 seconds of gate time (4.69 programs per minute).
Of these, 138 agreed and 261 differed with matching TIR and native
traces. The remaining probe imported `unittest.__main__`, which runs
the test entry point during import and reached the host callback limit.
The gate log retained only a prefix and a suffix. Count the typed
summary after checking its complete input set against the selection.

The host callback limit bounds reentry on a native stack independently
of the guest recursion limit. When the next entry would exceed it, report
the caller's last entered operation with its origin and runtime entry.
A callback before the first operation has no caller site. Keep both as
limits. The site locates the refused transition and does not establish
that the program recurses forever.

A failed proof must identify the operation that supplied it. On the
HF-1029 tee witness, an integer claim on a string result named only
`Call`. Report the function, block, operation index, source span and
callee identity when available. When a call returns, resolve this site
in the suspended caller before resuming its register file.

The comparison unit is a program on one selected backend. Each stream owns
one guarded reference process and the differential batch compiler. A
request carries the actual backend document, target pipeline, capabilities,
module roots, guest command name, oracle executable, exit status and both
byte lengths. Replay runs inside the adapter's output lease. Native and LLVM
supply the path they launch and WASI supplies its program name. The
differential adapters pass no trailing guest arguments. The runtime takes
separate lists for sys.argv and sys.orig_argv from that invocation. Reading
the test process arguments can change branches before the first pass.
Each transaction installs the guest inputs before publishing the runtime.
Empty roots explicitly clear the search input for that request. HF-954
shows why inheriting the corpus process's roots can misroute a difference.
Replies use a separate channel so guest bytes cannot impersonate an
observation. Consume one reply before retiring
that document. Report a refused execution separately from a differing
observation. A matching prefix alone earns no agreement. A backend-only
difference requires completed reference replay against pinned CPython 3.15.

The linked runtime publishes static references into its registry. Its
test image therefore retains immutable registry backing until the corpus
process exits, bounded by 16,384 images and 512 MiB for blobs, ready words
and the per-image array of unbound slots. Registry validation measures the
widest global layout while checking names. Admission reserves that width
before the first foreign-globals lookup needs storage. Switch only
between runtime transactions, after checking ready words. Each observation owns a fresh heap transaction, frame stack, slot
bindings and fuel. There is no cross-program guest state reuse.

For seed 821, case 246, the validator counted ten retired definitions as
weaker integer carriers. The reduced pass input is `%0 = ConstInt 1`,
`%1 = Copy %0`, `return %1`, with both definitions typed I64. After
forwarding, only %0 exists. Profiling the retained type annotation for
%1 fabricated a default carrier. Compare the intersection of actual SSA
definitions. The same test must still reject a surviving %0 that widens.
Input refinement derives the return type from the return operands before
optimization, so a generator return hint cannot explain this transition.

[Monty](https://github.com/pydantic/monty/tree/1bb5b87fbb9003e9edf6e45e6770ec44ee253e67)
([MIT](https://github.com/pydantic/monty/blob/1bb5b87fbb9003e9edf6e45e6770ec44ee253e67/LICENSE),
Pydantic Services Inc.) is design evidence only. Its
[resource types](https://github.com/pydantic/monty/blob/1bb5b87fbb9003e9edf6e45e6770ec44ee253e67/crates/monty-types/src/resource.rs)
distinguish time, memory and recursion exhaustion. Budget exhaustion
cannot establish a semantic difference. Its
[resumable execution](https://github.com/pydantic/monty/blob/1bb5b87fbb9003e9edf6e45e6770ec44ee253e67/crates/monty/src/run_progress.rs)
keeps the executor, suspended VM, heap and pending operations together.
A Molt restart from the last agreeing boundary would also require owned
handles, exception state, delayed releases, runtime globals, consumed
input and committed output. Copying registers alone would share writes
and duplicate effects. Until all of those can be restored, replay from
entry and skip only unobserved row changes. Monty's
[CPython exclusions](https://github.com/pydantic/monty/blob/1bb5b87fbb9003e9edf6e45e6770ec44ee253e67/crates/monty-datatest/vendor/cpython/skips.toml)
give each exclusion a reason. Molt retains the verified subset contract
as its sole behavior authority and CPython as sole oracle. No judge-local
exceptions or output normalization.

#### Execution evidence for HF-1029 and HF-214

Use the generating registry's ProofKind and the allocation's typed
definition. The old ledger list predates BoundsChecked and the retirement
of the old closed-field key. Do not make that list a second registry.
The reference host inspects operands before the effect, holds the witness
on the suspended caller and checks results before their first use.
Checking a result after an exception would read the exception sentinel.
Count entries through nested TIR calls, check pending state on both
edges and compare successful scalar tags, ranges and inline limits.
Recompute signed add, subtract and multiply in i128 before execution.
A claimed exact sum outside i64 fails even when later code discards it.
Read list and tuple storage before an indexed mutation.

Observe the class statement through the runtime stamp while the object
is pinned. Watch terminal release without retaining the instance, checking
live weak references and finalizers before storage retires. This samples
allocation and death. Intermediate class changes, transitive releases,
global observers and reliance after a producer has disappeared still need
checks at each use. A checked edge establishes only that execution.
Report unchecked observations separately, including non-arithmetic
I64Exact producers and deaths that were never seen. Refused paths,
unreached proofs and discarded operations provide no positive evidence.

The old SimpleIR constant folders and name-based pairing are absent from
the current pipeline. For their successors compare the result on each
side of a rewrite and test the asserted precondition even when results
agree. A changed claim names the stage where execution first contradicts
it. Neither the number of checks nor a matching final answer discharges
a missing reliance edge.

#### Judge boundaries and first migration

One operation row selects a primitive or a late-TIR body. Generate the
selection for execution, folding and lowering from `op_kinds.toml`.
StringFormat now uses a runtime_call row. The two borrowed arguments
go to FormatBuiltin with an owned result and a pending exception edge.
The generated contract takes precedence over export spelling in both
the judge and the shared backend walker. The old spelling lookup picked
a different helper and stopped 119 corpus programs.

RangeNew, GetAttrNameDefault, Abs, FrameLocals and generator send, throw
and close use the same generated call contract. For these preserved
operations the ABI supplies arity and custody. OrdAt uses its typed
opcode until terminal expansion to CallRuntime. The judge uses the same
entry on either side of expansion. The checked-loop pass emits
ShortAsciiSnapshot directly as CallRuntime. Its compiler-only import
declares a boxed argument and a borrowed result in `runtime_abi.toml`.
The generated invocation accepts both the inline integer and None
without exposing a new Python callable.

The word table also selects raw `FloatSqrt` for both judge hosts and
the backend walker. A raw f64 carries its own word. The concrete
primitive checks that representation before computing the IEEE root.
The late-TIR domain branch owns Python's negative-input exception.
Previously the immutable judge repeated that branch and the runtime
judge sought a boxed call for this instruction in
`basic/closed_world_math_direct.py`.

The wire table assigns `ExceptionFieldIndex` to a proven exception
member load. Both the walker and the runtime judge decode that payload
in the shared ABI bindings. The judge calls the site's existing
`exception_field_get` body for the owned result or pending exception.
A proven member has no name lookup or positional Python call.

A builtin with a dedicated wire kind selects that entry before generic
builtin lookup. Method cache sites belong to the immutable execution
image, so distinct cloned operations retain distinct sites. Stateful
locals belong to a poll function, identified by its entry address in a
compiled image and by its function slot when a trampoline is shared.
The task kind selects one ABI layout in the shared bindings module.
The layout sets the argument start, minimum frame size and completion
rule. A generator returns the allocated task. A coroutine or future
registers the current cancellation token. An async generator returns
a wrapper and releases the constructor's reference to its inner task.
The interpreter records the poll owner before completion can re-enter.
A poll borrows its receiver from the scheduler for the invocation. This
borrow permits reads. Every transfer or explicit release of the receiver
must consume a separate retained reference, including when the input SSA
value still names the original borrow.
Check release claims before the runtime clears weak references or runs
finalizers. A constructor can return a shared object, so keep distinct
claims per object and retire them only at committed death. Generator finalization can
resume the poll and a resurrected object still owns its original frame.

The `activation_slot` rows define reservation and observation of a
spliced frame identity. The verifier and judge read the same generated
roles. The activation owns a stable word per reservation. Registers carry
its SSA identity. Link, occupancy and finish borrow that place. The
verifier rejects any other operand use, including an argument on a
control-flow edge or a return. Neither a replacement nor terminal drop
insertion can owe a reference for the place. The generated reservation
role establishes this independently of any Python integer range proof.
The object stored there has its own lifetime (HF-1216). On capture
or pop, retire exactly the linked suffix. Finish clears the word before
releasing its payload. A refusal unwinds links before freeing storage.
This lets the judge follow [spliced frames](spliced_frames.md) without
using a native stack address as a Python integer. Ten observed programs
stopped at reservation, including `basic/tuple_loop_unroll.py`. On
9dc900f2e6 one of those ten agreed with CPython on final replay, one
reached the step limit and eight reached a release of the place itself.
The same run cleared all ten prior static cell binding refusals on final
replay. At 9fb09e04ec the eight invalid releases and the original
`basic/call_result_ownership.py` all agreed across final TIR, native
and CPython 3.15. Intermediate boundaries require separate checks.

On refusal unwind open class bodies before the activation that opened
them. During exception cleanup, publication of the requested literal
establishes success even when an earlier exception remains pending.

* For register moves the judge uses `TirOp::copy_value_source` directly.
  The registry names the move kinds. A bare move or admitted kind with
  one result and at least one operand forwards the value only when all
  operands name that same value. This judgment uses no alias analysis.
  The scalar judge currently calls SCCP's evaluator. The boxed judge has
  separate dispatch. Keep only pure primitives on explicit state with
  typed failure. Isolate runtime calls at the execution boundary.
* Today the verdict trusts the stepper, typed call bindings, the scalar
  folder, shared runtime and byte comparator. The interpreter inspects
  operands and terminator values itself to retire a discarded or published
  call temporary before drops. It uses no DCE analysis. Pass scheduling,
  guarded targets and lowering produce candidates. Check generated meanings
  independently against CPython.
* Require equal ordered observable traces across stages. Keep permitted
  differences in one data table, initially empty. Today separate stdout,
  stderr and exit comparisons miss interleaving and unprinted effects.
  Record compiler diagnostics separately. Shared runtime errors can make
  compiled and interpreted traces agree while both differ from CPython.
* Count refusals, missing meanings and never-fired rules separately.
  A stop before execution supplies no verdict. Today's callback site
  identifies the last entered operation and may precede the actual fault.
  The test runtime and the image share one first-failure record for the
  observation. A worker with no attached image records its callback kind
  there before raising the temporary exception. Catching that exception
  cannot convert a refusal into a guest result. Shared runtime workers
  borrow the document under the scoped publication described above.
  Each worker keeps its activation stack and runtime token local.

Reuse the corpus entry, debug prefix bisect and pass deltas for routing,
first difference and before/after comparisons. The SimpleIR solver tool
has separate registered consumers and supplies no TIR verdict.

Count a historical fault only when the unchanged source program agrees
with pinned CPython on the control and differs after restoring the faulty
compiler decision in isolation. Preserve identical oracle bytes and replay
both emitted documents in the same judge. Missing executions and limits
remain unscored. HF-875 in the findings ledger records the first such pair.

Later work includes representation and exception coverage, independent
boundary and metamorphic checks, additional historical mutations by family, stable
site selection, ownership permissions and observable use of generated values.

#### Additional prior art

Reviewed as design sources only. No external source or dependency was
incorporated.

| Work | License | Decision |
|---|---|---|
| [Cranelift interpreter](https://docs.rs/cranelift-interpreter/latest/cranelift_interpreter/) and [ISLE](https://docs.rs/cranelift-isle/latest/cranelift_isle/) | Apache-2.0 with LLVM exception | Separate step and state. Keep target selection at the instruction boundary. |
| [Alive2](https://github.com/AliveToolkit/alive2) and [lli](https://llvm.org/docs/CommandGuide/lli.html) | MIT and Apache-2.0 with LLVM exception respectively | Bound the claim by inputs and paths. Running lowered code alone cannot locate the first wrong pass. |
| [WebAssembly spec and reference](https://github.com/WebAssembly/spec) | [Apache-2.0 for code, W3C for specification](https://github.com/WebAssembly/spec/blob/main/LICENSE) | Share the typed syntax. Keep the executable reference outside deployment. |
| [K](https://github.com/runtimeverification/k) and [CompCert](https://github.com/AbsInt/CompCert/blob/master/LICENSE) | BSD-3-Clause and mixed INRIA noncommercial, commercial and LGPL terms respectively | Define observable transitions. Prove narrow claims with explicit hypotheses before attempting simulation of all effects. |
| [Csmith](https://github.com/csmith-project/csmith/blob/master/COPYING) and [Hypothesis](https://github.com/HypothesisWorks/hypothesis) | BSD and MPL-2.0 respectively | Generate from a defined domain and minimize within that domain. |
| [Miri](https://github.com/rust-lang/miri) | MIT or Apache-2.0 | Make unsupported execution explicit. Keep the host and observable state separate. |

## 6. Remaining dangerous-cell burndown plan

### 6.1 Current order

The unit of work is the complete structural change (per CLAUDE.md). Phase 2 is ONE arc; intermediate commits are allowed only if each is itself a complete, byte-identical piece.

1. **Closed:** mirror current reality into `op_kinds.toml`, generate `op_kinds_generated.rs` + `op_kinds_generated.py`, and route `kind_to_opcode`/classifier/effect/operand-ownership/result-validity facts through generated tables.
2. **Closed:** generated-file/type-domain synchronization lives in `tests/test_gen_op_kinds.py`; `audit_op_kinds.py --check` directly checks normalized runtime ABI facts. The historical spelling-baseline comparison is retired by steps 4a/4b.
3. **Dangerous-cell fixes, each a SEPARATE reviewed commit** (NOT folded into the migration):
   - (a) canonical `floordiv` spelling is closed: `lower_to_simple` emits `floordiv` and the generated mapper accepts `floordiv | floor_div`. Remaining cleanup, if scheduled, is deleting the explicit `floor_div` alias once no serialized or round-trip artifact can produce it.
   - (b) closed: `loop_index_*` is derived from `[[simpleir_control_kind]].pre_ssa_rewritten`, and the LLVM identity arms for `cast`/`widen`/`copy_var` are closed in the current audit.
   - (c) closed: `object_set_class` and `call_async` have dedicated LLVM arms with exact pointer/task ABI lowering. `call_async` remains explicitly non-eligible for the generic runtime fallback; it is covered only by its dedicated task-constructor arm.
   - (d) closed: `classifier_silent_fallthrough` is promoted to **explicit** `classifier_transparent_alias` rows, distinct from `classifier_no_heap_move`, so the `_ =>` default no longer silently buckets known runtime ops.

### 6.2 Key decisions / constraints

- **Canonical spelling = the frontend emission.** The frontend is the producer; `lower_to_simple` is a round-trip that should match it. Collapsing to the frontend spelling minimizes emitter churn and makes the wire vocabulary == the frontend vocabulary.
- **Aliases are first-class table data**, not code. The mapper's `|`-grouped arms (`"copy" | "store_var" | "load_var"`, `"shl" | "lshift"`, `"eq" | "string_eq"`, …) become `aliases[]` columns. This is where the round-trip/legacy spellings live, explicitly.
- **No default anywhere.** Every kind has an explicit `effect`, `classifier_class`, and `mapper_opcode` (or explicit `"copy"`). Rare path-sensitive result facts live in explicit rows such as `[[result_validity]]` (`IterNextUnboxed` result 0 is conditional-valid-only-on-edge). The generated Rust still ends in `_ =>` arms for runtime safety, but the sync test makes them unreachable for in-table kinds.
- **The vector reduction family** has four exact operation rows (`vec_sum`, `vec_prod`, `vec_min`, `vec_max`) in `classifier_owned_value`. Their manifest imports declare compiler-only boxed calls; LLVM uses the shared boxed runtime route, while native and WASM retain their numerical dispatch. A name prefix cannot establish a result ownership contract.
- **RC soundness invariant preserved** (per docs/design/foundation/20): the classifier's fail-closed direction (unknown → TransparentAlias = leak-not-UAF) is retained as the generated `_ =>` backstop; the table makes the *known* set explicit and total.

### 6.3 Anchors phase 2 edits (verified 2026-06-06)

- `src/molt/frontend/lowering/serialization.py:672` (`floordiv` emission), :267 (`copy_var` fusion), :2330 (BOX/UNBOX/CAST/WIDEN).
- `runtime/molt-ir/src/tir/ssa.rs:1902` (`kind_to_opcode` generated-table entry point), `runtime/molt-ir/src/tir/op_kinds_generated.rs:20` (`kind_to_opcode_table`), :29 (`floordiv`/`floor_div` alias arm).
- `runtime/molt-passes/src/tir/lower_to_simple/op_lowering.rs` (`_original_kind` restoration and `OpCode::FloorDiv => "floordiv"` lowering).
- `runtime/molt-ir/src/tir/op_kinds.toml` (`[[simpleir_control_kind]]`) for structural, CFG-boundary, pre-SSA, and SSA-only SimpleIR kinds.
- `runtime/molt-passes/src/tir/lower_from_simple.rs` (`normalize_loop_indices`) owns the counted-loop pre-SSA normalization. It consumes and returns an owned operation vector, reusing the allocation when no rewrite is needed. Initializers move before their lexical loop; recurrence updates resolve their explicit result identity against the nearest active loop declaring that carrier, including outer loops across younger physical scopes. Malformed or orphaned carriers fail before SSA passthrough.
- `runtime/molt-ir/src/ir_schema.rs` (`validate_normalized_simple_ir_ops`) checks the normalized/final boundary using the generated `pre_ssa_rewritten` classification. Frontend transport remains legal at source admission; final TIR projections, normalized labelled-flow consumers, and authored final-codegen fixtures reject residue with function, operation and available source identity. This check never rewrites final operations or replays SSA.
- `runtime/molt-backend-native/src/codegen_ssa/walk.rs` owns final TIR dispatch.
  `codegen_ssa/preserved.rs` and the typed runtime-call authority lower preserved operations.
- `runtime/molt-passes/src/tir/passes/alias_analysis.rs:496` (`copy_kind_mints_owned_value`), :535 (`classify_copy_kind`), :564 (`_ => TransparentAlias`), :645 (`copy_kind_is_explicit_no_heap_move`).
- `runtime/molt-passes/src/tir/passes/effects.rs` (`opcode_may_throw` / `is_side_effecting` / `opcode_effects` delegate to the generated effect oracle).
- `src/molt/frontend/lowering/op_kinds_generated.py` supplies pure/control sets to `frame_locations.py` for traceback publication. Rust typed SSA owns optimization effects; the Python optimizer projections are retired.
- `runtime/molt-ir/src/tir/mod.rs` (`is_structural`), `runtime/molt-ir/src/tir/cfg.rs` (terminator/leader/ender/cond-branch), and `runtime/molt-passes/src/tir/lower_from_simple.rs` consume generated SimpleIR control-kind tables.
- Precedents: `tools/gen_intrinsics.py` + `tests/test_gen_intrinsics.py` (the generator + sync-test pattern); `tools/stdlib_full_coverage_manifest.py` (the manifest-table pattern); `tools/audit_op_kinds.py` (this task's check-mode tool).

---

## 7. CI seed

`ty check src tests/findings` checks the generated closed Python operation
identities at their producers and typed consumers. Rust checks closed wire
identities and exhaustive fact/dispatch matches. `tools/audit_op_kinds.py --check`
exits nonzero on normalized boxed runtime ABI/export mismatches directly; no
spelling baseline admits them. Diagnose a reported mismatch against its ABI
source authority. `tests/test_frontend_op_kind_registry.py` retains the
independent producer census: frontend dormancy alone does not justify adding
or removing an opcode, and type membership does not prove a producer exists.

### 7.1 Current LLVM runtime ABI adjunct gate

The RuntimeFn generator guards the runtime-call seam (HF-821): every runtime entry a backend calls has a generated `RuntimeFn` record with its machine signature, linker symbol, execution context and effects, and `tools/gen_wasm_abi.py` refuses a record whose machine types differ from its Rust export. `MOLT_RUNTIME_CALLABLE_SYMBOLS` is availability only, decoded once into a typed `RuntimeFnSet`. Generic direct and preserved calls consume the generated boxed ABI; each argument is an object value and the result follows its owned, borrowed, poll, or void contract. LLVM attributes derive from the record's effects alone ([typed runtime imports](typed_runtime_imports.md)).

Fresh owned results require exact canonical operation membership. The four bounded
vector reductions declare fresh results individually in `classifier_owned_value`;
an operation name prefix never admits an ownership contract. Their canonical
manifest imports use `boxed_call = true`, with three object operands and an owned
return derived from the boxed ABI. The runtime packs `(result, last, count, more)`
into that result tuple. This compiler-only
admission does not make the reductions Python callables. LLVM obtains their
symbol, arity, machine declaration and result custody from the generated shared
projection. Its former reduction-specific symbol table, handler and conservative
signature rows are removed. The native and WASM numerical routes keep the same
runtime calls.

The shared LLVM positional emitter borrows each input, releases materialized
argument owners after the call, and binds or releases the owned tuple. The source
audits validate the same boxed contract against the runtime exports; no
reduction-specific exemption remains.

D10 (`owned_result_transparent_alias`) applies to the Copy operation vocabulary:
an operation must be emitted by a serialization handler or accepted by an exact
native routing slice or LLVM preserved-handler slice,
and the canonical mapper must reach Copy (explicitly or through its unmapped
fallback). This includes internally generated preserved operations. A same-named
boxed runtime callable alone does not establish this scope; ordinary Call results
have their own ownership path, so a service such as `platform_system` is not a
Copy-classifier entry. Advisory textual arm scans cannot establish scope either.
Within that scope, D10 reads `runtime_operation_return_specs`, projected from
the canonical import return authority plus op-loop, numeric-selector, and
constant-materializer operation mappings. This includes compiler-only mixed/raw
signatures without inferring ownership from an i64 machine carrier. Owned
runtime results have independent result custody; boxed bool, None, and inline
numbers obey the same protocol with no heap release. Borrowed binding/object
views, unpublished storage, raw bits, and void returns remain distinct contracts.
`TransparentAlias` means non-owning custody and does not itself union the result
with operand zero. Only the separate no-heap-move fact establishes that identity.
A D10 count is not a count of proven heap leaks; unexplained findings must not be
accepted into the baseline.

The explicit Copy custody classes are disjoint, so classifier precedence cannot
hide contradictory owner/non-owner rows. Numeric aliases `binop_floor_div`,
`unary_neg`, and `unary_pos` use their existing first-class opcode families;
`guarded_load` uses `LoadAttr` and preserves its field offset and original kind.
Its LLVM consumer shares the admitted field-load path with `load`. `call_async`
constructs an owned task or an owned async-sleep future. No allocation or escape
fact follows from these result-custody declarations.


### Owned lookup results and allocation facts

`classifier_owned_value` declares an independent result reference that its
consumer must release or transfer. It does not declare a newly allocated
object, disjoint storage, or a fixed callable identity. `builtin_func` covers
both unnamed runtime construction and named public lookup. The public lookup
may return any replacement object from the active namespace; it has dynamic
type, can alias any published object, and cannot inherit its name operand's
string type. Both forms return their own reference obligation.

The generated owned-value fact drives TIR type refinement, result custody,
LLVM's explicit-lowering check, the registry audit, and the binary-image
`owned_value_root` category. Fresh allocation remains a separate explicit
escape/constructor fact. Binary-image `heap_alloc_root` must not be inferred
from result ownership. Lookup effects remain conservative, including custom
mapping callbacks and exceptions.


### Mutable builtin calls are opaque

The `call_builtin` wire operation performs public namespace lookup. A name,
including a constant dynamic-name operand, is not callable identity. TIR does
not derive return types, constant results, container lengths, or leaf status
from that spelling. The old builtin-name result classifier and SCCP evaluator
are removed. A public replacement may return any value, mutate state, raise,
or call back into the program.

Explicit `range_new` and the `len` primitive retain their independent structural
contracts. Range specialization already admits only `range_new`; length-based
bounds elimination admits only the explicit length primitive. Public calls and
namespace mapping acquisition create opaque call-graph edges, preserving
recursion-guard requirements. Call effects remain conservative.


Dedicated module namespace acquisition shares the opaque runtime-builtin call
role: `ModuleGetGlobal` may invoke a captured mapping's item protocol;
`ModuleGetAttr`, `ModuleGetName`, and `ModuleImportFrom` may invoke module
attribute callbacks. Their result syntax must not establish a leaf function or
authorize native recursion-guard elision. `namespace_get`/`namespace_del` already
travel through ordinary opaque calls; no parallel spelling classifier is needed.


Explicit Python release operands have one generated projection in the ownership
module. `PythonLifetimeFacts` records canonical release roots once; lexical drop
placement consumes that set, and point availability consumes the same per-op
projection. `DecRef`, `DeleteVar` old-slot operands, and `CustodyEnd` therefore
cannot drift between release placement and lifetime facts. Terminal activation
lowering exposes yield/pending exits as Returns before shared ownership analysis;
there is no separate suspension-retain classification lane.


## Standalone Rust Python values

`molt-python-text` owns the dependency-free compact Python
text carrier and its surrogatepass decoder. IR literal admission and standalone
Rust programs use the exact same source; `PYTHON_STRING_SOURCE` embeds it without
copying an algorithm. The sole storage is canonical UTF-8/surrogatepass bytes:
ASCII costs one byte, scalar code points one to four, and each surrogate three.
Adjacent surrogate halves stay separate Python characters. Length and indexing
decode code points without a parallel wide representation; this uses linear scans
and avoids a code-point cache. Equality and ordering use canonical encoded bytes.

All standalone string producers, concatenation, repetition, indexing, iteration,
unpacking, containment, comparison, repr/ascii, metadata, and str conversions use
that carrier. Rust scalar text and stdout encoding are explicit strict edges:
surrogates fail encoding rather than being replaced or reinterpreted. Invalid
UTF-8/surrogatepass byte sequences fail shared literal admission; bytes literals
remain arbitrary byte sequences.

The source backend selects ordinary literals by generated opcode mapping, so
aliases share one materializer. Floating values emit from their IEEE bit pattern,
preserving infinities, NaN payloads and negative zero. Ellipsis and NotImplemented
have distinct variants. NotImplemented truth conversion follows target version
state (a TypeError from Python 3.14). Owned and transparent copy transport share
the backend value-copy primitive; independent identity, heap mutation, finalizer,
and control-flow capabilities are unchanged. Canonical integer aliases inherit
their numeric admission role, including load_const.

This establishes carrier and lowering structure, not a universal Python string
or runtime support claim. Runtime capabilities still gate protocols and unknown
wire operations still fail closed. Unicode-category-exact repr printability and
the complete warning protocol are not newly claimed by the source target.


## Frontend and executable wire vocabularies

Frontend optimizer effect tokens belong to the pre-serialization IR; they do not
register runtime operations. Executable source-target admission derives its wire
vocabulary only from mapper, control, runtime-role and explicit neutral wire facts.
Generation rejects overlap between those facts and the frontend effect authority.

The serializer validates its final output against the generated frontend semantic
authority after scalarization and fusion, rejecting tokens that escaped lowering.
It preserves wire names such as store_var and load_var instead of collapsing their
binding field roles into Copy. Preserved runtime wire operations keep their release
backend consumers. Unknown wire names remain the target admission obligation; this
boundary creates no target support list and uses no case-conversion heuristic.

Value transport keeps operand shape separate from ownership transparency.
Copy and owned-alias transports require one semantic read in their declared
field roles. The distinct unary `TypeGuard` TIR operation refines type facts.
Missing, extra, conflicting and undefined inputs remain invalid before backend
lowering.

Shared TIR `value_identity::no_heap_alias_source` validates the declared semantic
read count and projects the source into alias union, ownership and container
provenance. Pure-copy emission uses `TirOp::copy_value_source`. An alias fact alone
never authorizes removing an operation's effects.
