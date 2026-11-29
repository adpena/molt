# Inline sequence-iterator step (hot-loop-code lane, 2026-11-28)

Status: design for Goldfish review. Nothing is implemented. Lane branch
`perf/hot-loop-code`, base origin/main `20422c64c4`.

## 1. Problem: the measured ranking

Every number below is instructions retired (`/usr/bin/time -l`, macOS arm64,
release native LLVM, `molt build --release --backend llvm`) minus the
62.3 M-instruction startup of a `print(0)` program, divided by loop
iterations. The C reference is the same loop in C, `clang -O2`, minus a
`printf` program (12.2 M). Runtime calls come from a `MOLT_RUNTIME_CALL_CENSUS`
build of the same source. Molt output matched CPython 3.12.16 on every cell.

| benchmark | per iteration | C | ratio | runtime calls per iteration |
|---|---:|---:|---:|---|
| `bench_itertools_tee` (600k loop iterations, 800k `next`) | 1,399 | 14.3 | 98x | per `next`: `guard_builtin_bindings`, `missing`, `is_truthy`, `next_builtin`, `exception_pending`; inside, `itertools_tee_next` and 3 refcount entries |
| `bench_generator_chain` (per element) | 433 | 7.9 | 55x | `iter_next_unboxed` (the inner `for elem in it`) |
| `bench_gc_pressure` | 8,164 | 476 | 17x | `dict_from_pairs`, `list_from_values`, `list_append` |
| `bench_descriptor_property` | 62 | 3.8 | 16x | none |
| `bench_exception_heavy` | 2,740 | 318 | 8.6x | per raise: `exception_push`/`pop` x4, `is_truthy` x4, `context_set` x2, `missing` x2, 6 more |
| `bench_struct` | 372 | 467 (`malloc`/`free` kept), 0 (clang elides them) | 0.8x | `heap_alloc`, `heap_free` |

Probes isolate the two worst cells' common cost, the runtime iterator step:

| probe | per element |
|---|---:|
| `for x in range(n)` (counted loop, proven) | 8 |
| `for x in it` over an unproven `range` (`probe_iter2`: `for it in iterables: for x in it: total += x ^ 1`), slope of N and 2N | 293 |
| `next(it)` over `iter(range(n))`, closed premise, no guard | 388 |
| `next(a)` over a `tee` reader, closed premise | 1,235 |

The in-process pc sampler (`MOLT_RUNTIME_PC_SAMPLER`) on `probe_iter2` puts
77 of 107 loop samples (72%) in the runtime step:
`molt_iter_next_unboxed_attached_body` 31, `sequence_iterator_next` 22,
`range_components_i64` 21, `range_value_at_index_i64` 6. The compiled loop
holds 30. So about 210 of 293 instructions are the runtime call that steps an
exact range iterator, a step CPython 3.12 runs as one specialized instruction
(`FOR_ITER_RANGE`) and C runs in about 3.

`bench_generator_chain` spends one such call per element: its generator is
already fused (census: no resume entry per element), and the inner loop
iterates `it`, an element of a `*iterables` tuple that no type proves.

The cause: an unproven `for` loop compiles `IterNextUnboxed` to a call of
`molt_iter_next_unboxed` on every iteration, even when the iterator is the
runtime's plain sequence iterator over an exact list, tuple or range. No fact
can prove the iterable's kind here; the kind is a heap fact, as a list's
storage kind is for `xs[i]` (call_anatomy.md 4.5a, "List items").

## 2. Goals and non-goals

Goals:

- An `IterNextUnboxed` whose iterator is a `TYPE_ID_ITER` over an exact list,
  compact int list, tuple or step-1 inline-int range advances inline, with no
  runtime call, on every backend (Cranelift, LLVM native, LLVM wasm32).
- Every other iterator, and every exhaustion, error or unusual state, runs the
  runtime entry exactly as today.
- Measured: `probe_iter2` and `bench_generator_chain` instructions retired fall
  (estimate: about 293 to about 100 per element and 433 to about 240), with no
  regression beyond noise on the other measured cells.

Non-goals (each is a later slice with its own measurement):

- `next(it)` (`molt_next_builtin`) and the `molt_missing()` call that supplies
  its absent default. The same generator can serve it; this slice keeps one
  consumer.
- Native iterator classes (`tee`, `map`, `zip`, generators): their step stays
  the runtime's `native_step`.
- The builtin-binding guard in `bench_itertools_tee`: its module premise is
  open (`foreign_writes=None`, 14 noncanonical imports, both functions
  opaque activations) because `consume` imports `json` and `time`. Separate
  HF-226 precision work.
- Ranges with a step other than 1, compact bool lists, strings, bytes and
  bytearrays: they take the runtime entry.
- A free-threaded build: every step takes the runtime entry, as list items do.

## 3. Prior art

- CPython 3.12 `Python/bytecodes.c`: `FOR_ITER_LIST`, `FOR_ITER_TUPLE` and
  `FOR_ITER_RANGE` specialize `FOR_ITER` after a type check of the iterator
  (`Py_TYPE(iter) == &PyListIter_Type`). The range iterator keeps raw C longs
  (`_PyRangeIterObject`: `start`, `step`, `len`), so its step is a compare, an
  add and a small-int box. Molt is AOT and cannot respecialize, so the type
  check stays in the code: it is a heap-kind dispatch, not a binding guard.
- Molt's own `molt_codegen_abi::list_item` (call_anatomy.md 4.5a, "List
  items"): an unproven `xs[i]` tests the type id inline and reads the storage,
  everything else calls the unchanged entry. `bench_tuple_index` -23%,
  `fannkuch_redux` -17%. This design copies its structure, its admission and
  its `attempt`/`cold` contract.
- PyPy and V8 inline array iterator steps in their JITs behind a map or class
  check; same shape.

## 4. Mechanism

One builder-parametric generator, `molt_codegen_abi::iter_step`, owns the
meaning. The walker's `IterNextUnboxed` lowering
(`codegen_ssa/containers.rs`, `iterator_out_words`) places it as a site body
in place of the direct runtime call. The backends only place the site helper,
as they place `ItemGet` today.

```text
attempt {
  require is_ptr(it); p = unbox_ptr(it)
  require type_id(p) == TYPE_ID_ITER
  t = load [p + ITER_TARGET_OFFSET]; require is_ptr(t); q = unbox_ptr(t)
  i = load [p + ITER_INDEX_OFFSET]          ; usize, ITER_EXHAUSTED = MAX
  kind = type_id(q)
  LIST, LIST_INT: len, data = MoltVec of q; require i <u len
                  LIST: item = load [data + 8i]; retain(item)
                  LIST_INT: item = box_inline_int(load [data + 8i])
  TUPLE:          len, data = tuple storage of q; require i <u len
                  item = load [data + 8i]; retain(item)
  RANGE:          start, stop, step = 3 words of q
                  require all three inline ints; require step == 1
                  require stop >s start; require i <u (stop - start)
                  item = box_inline_int(start + i)
  any other kind: fail
  store [p + ITER_INDEX_OFFSET] = i + 1
  store [out] = item
  done = FALSE_WORD
} else {
  done = cold(it, out)                        ; molt_iter_next_unboxed, unchanged
}
```

The site keeps the runtime entry's contract word for word: it returns the
`done` word (`False`, `True`, or `None` with an exception pending) and writes
one owned word to `out` as its last action. So `iterator_out_words` keeps its
slot array, custody and completion binding; only the call becomes the site.

## 5. Invariants

1. One meaning: the inline step exists only in `iter_step`; no backend spells
   it. The runtime's `sequence_iterator_next` stays the one authority for
   every case the generator does not admit, and for every exhaustion.
2. The fast path admits exactly the runtime's sequence-iterator kinds that
   `native_step` serves first (`TYPE_ID_ITER` whose target is LIST, LIST_INT,
   TUPLE or RANGE), and it produces the same item and the same next index as
   `sequence_iterator_next`. It never admits a target the runtime would send
   elsewhere.
3. Exhaustion is never inline: `i == len`, an exhausted iterator (target None
   or `ITER_EXHAUSTED`) and an empty range all take `cold`, which releases the
   target (`iter_finish`) exactly once, as today.
4. Layout has one authority: `ITER_TARGET_OFFSET`, `ITER_INDEX_OFFSET` and the
   three `RANGE_*_OFFSET` constants live in `molt_codegen_abi` beside
   `LIST_STORAGE_*`; the runtime's accessors (`object/layout.rs`
   `iter_target_bits`, `iter_index`, `iter_set_index`, `range_*_bits`) read
   through those constants, so a layout change moves both or fails to build.
5. Under the GIL nothing between the length load and the element load runs
   Python code, so a list cannot resize under the step (list_item invariant
   3). A free-threaded build compiles only `cold`.
6. A range item is an inline int by construction: `start <= start + i < stop`
   and both bounds are inline ints, so `box_inline_int` cannot overflow. A
   step other than 1, or a bound outside the inline window, takes `cold`.
7. The iterator is borrowed; the item written to `out` is owned (retained for
   a boxed element, a fresh inline int otherwise), as the entry's is.

## 6. Alternatives considered

- **Tune the runtime entry** (cache range components, skip the exception
  scope). Rejected: a cheaper runtime call is still a runtime call per
  iteration (AGENTS.md, closed world); the entry's call, prologue and three
  boxed-word decodes remain. It would also leave the generic `for` loop at
  about 150 instructions against C's 3.
- **Prove the iterable's kind** (type flow through `*iterables`). Rejected for
  this cell: the tuple's element types join two ranges here, but in general an
  unproven iterable is the common case (parameters, container elements).
  Proofs already devirtualize the proven case (`iter_devirt`, `range_devirt`);
  this design serves the unproven remainder. Both stay.
- **A dedicated range-iterator object with raw `start/step/len`** (CPython's
  layout). Better data design, and it would admit any step without a
  multiply. Rejected for this slice: it changes the runtime representation,
  `iter()`/`reversed()` producers, pickling and `__length_hint__` consumers.
  The step-1 admission captures the measured cells; the representation change
  is the follow-up if a non-unit step shows up hot.
- **Fix it inside each backend**. Forbidden (AGENTS.md: meaning lives once).
- **Add a multiply primitive to admit any step**. Rejected now: `step * i`
  needs an overflow proof and a new builder primitive in every backend and in
  the test machine for an unmeasured case.

## 7. Risks and mitigations

- Code size: the site body is about 40 instructions per unproven `for` loop.
  Each backend places it once as an always-inlined helper, as `ItemGet` is.
  Mitigation: measure binary size of the six benchmarks before and after;
  report it.
- Semantics drift from the runtime: mitigated by invariant 2 and by a
  differential that runs every admitted kind and every edge (mutation during
  iteration, append after exhaustion, empty and negative ranges, a list
  subclass, a generator-delegated iterator) against CPython.
- A wrong admission of a hash iterator: hash iterators share `TYPE_ID_ITER`
  but their target is a dict, set or view, which no admitted kind matches.
- WASM: LLVM wasm32 places the same helper; the pointer mask and offsets are
  target-independent words. The wasm32 differential cell covers it.

## 8. Test plan

- Generator unit tests on the codegen-abi test machine
  (`iter_step/tests.rs`): each admitted kind steps and writes the same item and
  index as a model of `sequence_iterator_next`; each refused case (wrong type,
  exhausted, empty range, step 2, out-of-window bound, free-threaded) reaches
  `cold` with the iterator unchanged. The model is the runtime's documented
  rule, not the generator's code.
- Differential `tests/differential/basic/iteration_inline_step.py` (new),
  native Cranelift, native LLVM and LLVM wasm32: list (generic and compact
  int), tuple, range (positive, empty, negative start, near the inline-int
  limit, step 2 and -1), list mutated by append/pop/clear during iteration,
  re-iteration after exhaustion and an append, a list subclass with and
  without `__iter__`, nested loops over a tuple of iterables (the
  `bench_generator_chain` shape), a dict iterator (refused kind).
- Existing cells that must stay green: `generator_range_loops.py`,
  `builtin_iterators.py`, `iter_methods.py`, the generator-fusion
  differentials, and `molt-backend-native` lib tests for the walker.
- Cost: interleaved instructions-retired A/B against main, three pairs or more,
  on `probe_iter2`, `bench_generator_chain` and the other five benchmarks;
  census confirms `molt_iter_next_unboxed` falls to the exhaustion count.

## 9. Consumers this changes

- `runtime/molt-codegen-abi/src/lib.rs`: the new module and the five layout
  constants.
- `runtime/molt-codegen-abi/src/iter_step.rs`, `iter_step/tests.rs` (new).
- `runtime/molt-runtime/src/object/layout.rs`: iterator and range accessors
  read the shared offsets (invariant 4).
- `runtime/molt-backend-native/src/codegen_ssa/builder.rs`: a `SiteBody`
  variant, `IterStep`.
- `runtime/molt-backend-native/src/codegen_ssa/containers.rs`:
  `iterator_out_words` places the site for `IterNextUnboxed`.
- `runtime/molt-backend-native/src/llvm_backend/lowering/list_item.rs` (or a
  sibling `iter_step.rs`): LLVM's site helper placement.
- `runtime/molt-backend-native/src/native_backend/simple_backend/list_item.rs`
  (or sibling): Cranelift's placement.
- Walker test fakes that enumerate `SiteBody` variants
  (`codegen_ssa` tests, `llvm_backend/lowering/tests/calls_and_containers.rs`).
- `tests/differential/basic/iteration_inline_step.py` (new) and its proof cell.
- `docs/design/foundation/call_anatomy.md` stage 4 row and 4.5a (a new
  "Sequence iterator steps" note), and the owning ledger row in
  `docs/agent/V1_HANDOFF_FINDINGS.md` (HF-847 family P).

No environment variable, generated table, op kind or registry changes.

## GoldfishContext

- runtime/molt-codegen-abi/src/list_item.rs
- runtime/molt-codegen-abi/src/lib.rs
- runtime/molt-codegen-abi/src/boxed_word.rs
- runtime/molt-codegen-abi/src/frame_record.rs (FrameBuilder)
- runtime/molt-codegen-abi/src/test_machine.rs
- runtime/molt-runtime/src/object/ops_iter.rs (`native_step`,
  `sequence_iterator_next`, `molt_iter_next_unboxed_attached_body`)
- runtime/molt-runtime/src/object/ops.rs (`range_components_i64`,
  `range_value_at_index_i64`)
- runtime/molt-runtime/src/object/layout.rs
- runtime/molt-runtime-constants/src/constants.rs (`ITER_EXHAUSTED`)
- runtime/molt-backend-native/src/codegen_ssa/containers.rs
- runtime/molt-backend-native/src/codegen_ssa/builder.rs
- runtime/molt-backend-native/src/llvm_backend/lowering/list_item.rs
- runtime/molt-backend-native/src/native_backend/simple_backend/list_item.rs
- runtime/molt-passes/src/tir/passes/iter_devirt/mod.rs (proven-case sibling)
- docs/design/foundation/call_anatomy.md (4.5a "List items")

## Skeleton (Rust, `runtime/molt-codegen-abi/src/iter_step.rs`)

Global invariants G1-G7 are section 5's invariants 1-7.

```rust
//! One builder-parametric generator for a compiled sequence-iterator step
//! (`IterNextUnboxed` over an unproven iterator; call_anatomy.md 4.5a).
//! Owns the meaning once (G1); backends place it as a site helper.

use crate::frame_record::FrameBuilder;
use crate::list_item::ListLocking;

/// `TYPE_ID_ITER` payload: the target's boxed word (None once exhausted).
pub const ITER_TARGET_OFFSET: i32 = 0;
/// `TYPE_ID_ITER` payload: the next index, a `usize`; `ITER_EXHAUSTED` is MAX.
pub const ITER_INDEX_OFFSET: i32 = 8;
/// `TYPE_ID_RANGE` payload: start, stop and step as boxed words.
pub const RANGE_START_OFFSET: i32 = 0;
pub const RANGE_STOP_OFFSET: i32 = 8;
pub const RANGE_STEP_OFFSET: i32 = 16;

/// The sequence target kinds the inline step admits (G2). Closed: a kind not
/// listed takes `cold`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StepTarget {
    /// `TYPE_ID_LIST`: a boxed element, retained.
    List,
    /// `TYPE_ID_LIST_INT`: a raw inline int, boxed.
    ListInt,
    /// `TYPE_ID_TUPLE`: a boxed element, retained.
    Tuple,
    /// `TYPE_ID_RANGE` with inline-int bounds and step 1 (G6).
    UnitRange,
}

/// One step of a borrowed iterator, writing one owned item to `out` and
/// answering the runtime entry's `done` word (G7).
///
/// Requires: `iterator` is a borrowed boxed word; `out` is the address of one
/// writable word that no Python code reads until this returns.
/// Ensures: on the fast path the item is the one `sequence_iterator_next`
/// would produce, the iterator's index advanced by one, `out` holds the owned
/// item and the result is the `False` word (G2); otherwise the result and
/// `out` are exactly what `cold(iterator, out)` produced (G3), and the fast
/// path changed nothing. Under `ListLocking::FreeThreaded` only `cold` is
/// emitted (G5).
/// Raises: nothing on the fast path; `cold` may leave an exception pending
/// and answer the `None` word.
pub fn generate_iter_step<B: FrameBuilder>(
    b: &mut B,
    iterator: B::Word,
    out: B::Word,
    locking: ListLocking,
    cold: impl FnOnce(&mut B) -> B::Word,
) -> B::Word {
    let _ = (b, iterator, out, locking, cold);
    todo!("section 4")
}

/// Inside `attempt`: admit the iterator and its target, load the index and
/// return the target pointer, its kind and the index; a failed test has
/// branched to `cold` (G2, G3).
fn admit_sequence_iterator<B: FrameBuilder>(
    b: &mut B,
    iterator: B::Word,
) -> (B::Word, B::Word, B::Word) {
    let _ = (b, iterator);
    todo!("type id, target pointer, index")
}

/// Inside `attempt`: the item at `index` of a unit range `target`, an inline
/// int, after requiring inline-int bounds, step 1, `stop > start` and
/// `index <u stop - start` (G3, G6).
fn unit_range_item<B: FrameBuilder>(b: &mut B, target: B::Word, index: B::Word) -> B::Word {
    let _ = (b, target, index);
    todo!("section 4, RANGE")
}
```

Typed facts: every fact above is a closed type or a machine word. The target
kind is `StepTarget`; the threading mode is the existing `ListLocking`; offsets
are `i32` constants with one home (G4). No string, map or untyped value
carries a fact. `SiteBody::IterStep` carries no payload; its cold entry is the
fixed `RuntimeFn::IterNextUnboxed`.
