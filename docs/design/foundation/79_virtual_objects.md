# 79. Virtual objects and lazy frame homes (HF-682)

Status: design, 2026-11-29 (integrator). The V1 ledger row HF-682 owns state and order; this
document owns the mechanism, its invariants and its targets.

## Problem

Short-lived objects reach the heap, and the reason is structural, not a missing peephole.
`bench_struct.py` allocates one `Point` per iteration and never lets it leave `main`. Its final
TIR (2026-11-29, LLVM, release) holds, per iteration:

- `object_new_bound` (the allocation), with an exception check after it;
- the inlined `__init__` as two fixed-offset field stores, each with an exception check;
- `frame_home_store` of `p`: the frame keeps every local in a home so a traceback, `f_locals` or
  a signal handler can read it;
- two more field stores (`p.x = i`, `p.y = i + 1`), each with an exception check.

SROA (`passes/sroa`) refuses both allocations: `nothrow=false arbitrary_heap=true
escape_state=GlobalEscape`. The escape is the home store. The same cause keeps every object
that a local names on the heap:

| Cell (macOS arm64, release, instructions per iteration) | Molt LLVM | C | CPython 3.15 |
|---|---:|---:|---:|
| `bench_struct` / `struct_point` | 373 | 0 | 1,718 |
| `gc_pressure` (after the family Z slices) | 5,266 | 474 | 3,759 |
| `d = {"memo": None}` (a keyword call's dict) | 2,029 | - | 528 |
| `rv = (i, None, i, None, None); a, b, c, d, e = rv` | 3.08x CPython | - | 1x |

## Mechanism

Four parts, each a general primitive. Together they make an object that no code outside the
function can reach a set of SSA values, allocated only where something can observe it.

1. **Allocation effects.** A planned class allocation is its own operation with allocation-only
   effects (`ObjectAllocPlanned`, family Z slice S1): it reads no arbitrary heap and runs no Python
   code. As built (V4 slice 1, owner decision 2026-11-30), its size is fixed when it is compiled,
   so it raises nothing: allocation failure splits into two typed effects
   (`allocation_failure` in `op_kinds.toml` and `runtime_abi.toml`; verified-subset contract,
   "Allocation failure"). A fixed-size allocation (a planned instance, a tuple, list, dict or
   slice literal, a boxed int, a literal constant) ends the process with one diagnostic; a
   size-dependent one raises `MemoryError`. `memory_error_only_throw_opcodes`,
   `literal_materialization_opcodes` and `op_failure_is_unobservable` are deleted, and with them
   placement's cold failure checks: a fixed allocation is no reader and has no check.
2. **Field stores that cannot raise.** A fixed-offset store releases the field's previous value;
   it can run code only if that value can finalize. A store into an object this function
   allocated, before the object escapes, releases a value the function itself stored (or the
   allocation's empty word), so its finalizer fact is known. Those stores carry the nothrow proof
   and their exception checks go (HF-866's one recorded proof).
3. **Lazy homes for owned bindings.** `frame_home_placement` today moves a home write to the paths
   where a reader can run, but only for values that own no reference, and only in innermost loops.
   It extends to owned bindings whose previous binding is finalizer-free and weakref-free (release
   timing is then unobservable), in every loop and in straight-line regions. Readers are unchanged:
   operations that may raise or run Python, truth tests through Python, returns, finalizing
   releases, and the slot's own `frame_home_load`/`frame_home_take`. After this, a home store no
   longer sits on the hot path, and the only escape left for `p` is the cold home write.
   Ownership decides where this runs. A `frame_home_store` transfers one reference into the frame
   record and binds its result as a borrowed view; the write releases the previous binding
   (`codegen_ssa/frame.rs`, `write_home`). Today's placement runs after drop insertion, which is
   sound only for values that own no reference. For owned bindings the placement runs before drop
   insertion: drop insertion then sees no eager store and releases each binding at the end of its
   SSA lifetime, and each lazy write at an observation point acquires its own reference into the
   home. The stale home keeps at most one older object per slot alive until the next write or the
   frame's exit, which the finalizer- and weakref-free premise makes unobservable.
4. **Partial escape analysis with materialization** (Stadler, Wurthinger and Mossenbock, CGO 2014).
   Per allocation, a flow-sensitive state: *virtual* (the class and one SSA value per field) or
   *materialized* (an object value). Field loads and stores on a virtual object read and replace
   its field values. At an escape point the object is materialized once on that path: allocate,
   store the current field values, and use the object from then on.
   As built (V3, `passes/partial_escape`, 2026-11-30), the pass runs in the drop phase after owned
   placement (part 3) and before drop insertion, so placement stays the one reader model: each
   home write placement left (at a reader, on a poll's cold path, on a loop exit, on an
   allocation's failure edge) is a materialization point, and V3 owns the web of the object
   (copies, and block parameters every edge of which passes the web or `None`), the field
   dataflow, the scalarization of a carrying header's parameter into one parameter per field,
   and the materialization builder. Every other use (a call, a return, a store into another
   object, a check's payload, an eager home store with a view) keeps the object on the heap.
   A materialization publishes the object: a reader may keep it or change it. The pass tracks
   each object's publication (PEA's *materialized* state) as a forward dataflow over the web. A
   later write of a published object reuses it. A merge of published and unpublished paths
   carries the object, or `None`, in a block parameter. A write after that merge tests the
   parameter and allocates only on `None`. A field access after a possible publication, and an
   exception edge that merges the two states, refuse the candidate. A materialization is a
   fixed allocation and takes no check (V4 slice 1). A body with handlers is still refused. Spliced frames
   (`spliced_frame.rs`) and `local_raise_transfer::virtualize` use the object as an escape until
   they list a virtual object as its field values (Graal's `VirtualObjectState`).
   As built (V4, 2026-11-30), a fresh tuple or dict (`TirOp::fresh_container`: `BuildTuple`,
   `BuildDict` and the frontend's `tuple_new`/`dict_new` carriers, one recognizer) is a second
   allocation kind in the same lattice, dataflow and builder: its fields are its constructor
   operands, nothing stores into it, and a materialization reruns the constructor over the
   current fields. Fact 1 marks it quiet when no global lifetime observer exists (neither can be
   weakly referenced), every item, key and value releases no code, and every dict key is an exact
   scalar that hashes without code. An owned alias (`binding_alias`, an inlined callee's parameter
   binding) is another name of the object. Before placement, an `UnpackSequence` of a fresh tuple
   whose count matches reads its items (`deforestation::tuple_scalarize`), whatever else uses the
   tuple, so the unpack is no reader.
   As built (V4d, 2026-11-30), every other use is an escape: a call, a return, a store into
   another object, an identity test, an edge to a parameter outside the web. The escape
   materializes the object once on its path and reads it. The state is `Virtual`, `Real` or
   `Mixed`, with whether the home slot holds the object (`Holds`, `Stale`, `Mixed`); a write
   of a `Real` object the slot holds is dropped, one the slot may not hold writes it again. A
   web whose sites read the object (an escape, or a write the slot may not hold) carries the
   object, or `None` where it is still virtual, through each merge. At a single-predecessor
   block, the transfer binds the incoming object's state to the original web parameter,
   even after its block arguments have been expanded into field values. Other webs carry
   the `bool` flag V3 built, which costs no reference count in a loop. A web parameter that some
   edge passes `None` (a binding before its loop's first iteration) carries a presence flag, so
   `d = None; for ...: d = {...}; return d` builds the dict once after the loop, or returns
   `None` when the loop never ran. A guarded site (a `Mixed` or presence test) splits its block
   into a guard chain, the materialization and a join; one block holds at most one. A lifetime
   boundary (`CustodyEnd`, an inlined callee's scope exit) of a quiet object is no escape:
   its release time is unobservable (fact 1). The pass never takes its own materializations
   as candidates again.
   As built (2026-12-23), one object may have several names: an edge passes it to a parameter
   while the old name lives on. The dataflow carries which names may have one object. A build or
   a store through one name puts the others out of date, unless they read the object already
   built, and a read through an out-of-date name refuses the candidate. The field values at a
   block are the fixed point over its edges. A field on which the paths into a block differ becomes a
   parameter of the block, for an object that a parameter carries and for one that none does, so a
   loop reads what its last turn stored. A field that one path never stored, or on which the paths
   into a handler differ, is unknown there. Only a later read of that field, or a later build of the
   object, refuses it, and the refusal names the field; with no later use nothing is refused. A heap
   object takes a reference to its class and to each value stored into it, and the pass removes those
   references with the object. So each borrowed value gets an owner where the object took its own
   (`held_owners.rs`, `Replacements::record_held`; note 20, section 1.2), once for each store, and
   only when the pass removes the object. No later event then matters: not a write to the slot, not
   the frame's exit, and not a frame proxy write. A class whose borrow may end refuses the object. The
   ownership module says which borrows may end. Only a block that a path reaches holds candidates,
   and each round of the pass takes one object out of a set fixed at the start, so the rounds end. An
   operation that can leave for a handler builds the object it reads first, so the handler gets
   the built one. A lifetime boundary of a value that a virtual object holds goes, since the
   object still holds the value. The reference interpreter judges the pass: a body and its
   rewrite must show each call and return the same objects (`tests/judged.rs`).

The existing `escape_analysis` and `sroa` passes become the all-paths special case of part 4 and
are replaced by it, with the name-keyed SimpleIR escape pass and its switch deleted (HF-682).

## Facts this design needs, and where they come from

Every fact below is computed once, recorded on a typed TIR value or call operation, and read by
every consumer; none is re-derived from shape (AGENTS.md, "Facts live on typed SSA values").
The single closed-world analysis of HF-938's core supplies the facts that need the whole program;
TIR's own module phase supplies the rest until then.

1. **Release observability, per class** (premise of part 3 and part 4). Releasing an instance of
   class `C` can be observed when `C` or a class on its MRO defines `__del__`, when the program can
   form a weak reference to an instance of `C`, or when the program reaches a global lifetime
   observer. The runtime ABI manifest (`runtime/runtime_abi.toml`) declares, per runtime entry,
   the operands it weakly references (`weak_reference_operands`, for `weakref_register`, the weak
   containers and `weakref.finalize`) and whether it observes lifetimes globally
   (`observes_lifetimes = true`, for `gc_get_objects`, `gc_get_referrers`, `gc_get_referents` and
   `sys_getrefcount`). The runtime ABI generator (`tools/gen_intrinsics.py`) emits both as typed tables. A module pass reads every call to
   those entries: the type flow's exact class of each weakly referenced operand joins the
   observable set; an operand whose class is unknown, or any reachable global observer, makes every
   class observable. The result is one bit per `ClassId`, recorded with the class's exact members
   (`ExactMembers`), and a refusal names the call site that made a class observable.
2. **Escape summaries on calls** (`CallFacts.args_noescape`, `CallFacts.no_alloc`). Escape
   analysis computes whether a callee lets each argument escape and SROA computes which
   allocations a body realizes, then both discard the answer (`tools/call_fact_coverage.py`:
   TRANSIENT). Both become per-callee summaries, computed bottom-up over the call graph's strongly
   connected components and attached to each call site. Part 4 treats a call whose argument does
   not escape as a non-escaping use: a virtual object passed to it is materialized into a stack
   slot instead of the heap (HotSpot's `ArgEscape`), and a fully inlined callee needs nothing.
3. **Fresh-object stores** (part 2). A store into an object this function allocated, before the
   object can escape, releases a value the function itself stored or the allocation's empty word.
   The proof is recorded on the store (HF-866's one nothrow proof), so check elimination and the
   exception-region verifier read the same fact.

## Invariants

- **Identity.** A materialized object is one object on every later path; `is` and `id()` never
  see two. Two materializations on different paths that later merge produce a block parameter,
  not a second allocation.
- **Finalizers and weakrefs.** A class whose instances can finalize, or whose instances the closed
  program can weakly reference, is never virtual: its release time is observable.
- **Reference counts.** A virtual object owns no reference; each field value's reference is owned
  by its SSA value, exactly as the store would have transferred it. A borrowed value has none, so
  the pass takes one at the store. Materialization transfers
  them into the object. No path releases or leaks a field value differently from the eager code.
- **Frame observation.** Every observer sees the bindings the eager code would have shown: the
  frame state at each observer either binds the materialized object or materializes it first.
  `sys._getframe`, tracebacks and `f_locals` are differentials, on 3.12 and 3.15.
- **One authority.** Escape points, readers and materialization have one implementation shared by
  the inliner (stage 7, HF-824), frame-home placement and this pass. The tee readers' materializing
  exits (`hotcode.design3`) are an instance, not a second mechanism.

## Verification

Each slice that consumes a new fact passes three independent checks before it lands:

- **Differentials** against CPython 3.12 and 3.15 on Cranelift, LLVM native and LLVM wasm32: the
  frame-observer families (`sys._getframe`, tracebacks, `f_locals`), identity (`is`, `id`),
  finalizer order (`__del__` with lazy homes), and weak references (callbacks and liveness).
- **Translation validation** of every rewrite through the pass-delta records
  (`tools/translation_validator.py`), and the independent fact checker of HF-204 for any fact that
  removes a check.
- **Generative fuzzing** (`tools/fuzz_compiler.py`) with programs that allocate in loops, rebind
  locals, raise inside loops and observe frames, shrunk to a differential case on any mismatch.

## Targets and order

| Slice | Change | Measured target |
|---|---|---|
| V1 | parts 1 and 2 (lands with family Z S1) | `bench_struct` checks in the loop: 5 -> 1 |
| V2 | part 3, owned lazy homes in loops | `p`'s home store off the hot path |
| V3 | part 4 for allocations whose only escapes are cold | `bench_struct` LLVM 373 -> at most 20; `struct_point` the same |
| V4 | part 4 for tuples and keyword dicts | the tuple-unpack cell below CPython; `d = {"memo": None}` at or below 528 |
| V5 | retire `escape_analysis`, `sroa` and the SimpleIR escape pass | deletions; every V1-V4 cell unchanged or better |
| V6 | tuples across a return (next section) | barnes_hut and pprint: no `molt_tuple_from_values` or `molt_unpack_sequence` per call of a proven callee |

Each slice states its numbers on LLVM, Cranelift and wasm32 before it lands.

## V6: tuples across a return (design, 2026-12-07)

**Cost.** A tuple returned and unpacked by its caller escapes at its birth, so part 4 cannot
remove it. Per iteration (release LLVM, arm64, 3.15, runtime call census), barnes_hut runs
2,260,982 `molt_tuple_from_values` and 2,260,982 `molt_unpack_sequence`, plus the tuple's release.
pprint runs 2,200,003 and 1,300,000. CPython executes 6.51M returned tuple displays per loop over
the corpus. Census: CPython 3.15 Lib has 1,132 `return <tuple>` of 16,591 returns and 1,502
unpacked call results; SQLGlot has 43 and 69; pyperformance has 18 and 11.

**Fact.** `TirFunction::return_shape: ReturnShape` is `Boxed` or `Tuple { arity }`. One module
pass after V4 sets `Tuple { arity: N }` when every `Return` returns a `fresh_container` tuple of
N items, or a call result whose callee is itself `Tuple { arity: N }`. The pass iterates to a
fixed point over each call-graph SCC, so recursion (`calculate_force`) and forwarding (pprint's
`format` returns `self._safe_repr(...)`) both qualify. Generator, coroutine and async-generator
bodies stay `Boxed`, because their return value travels in `StopIteration`. N must fit the
target's return registers, a constant from the typed target capability plan.

**Primitive.** The one late-TIR pair is `ReturnMulti(v1..vN)` in the callee and `CallMulti` in
the caller, with N SSA results. Both backends lower it, and wasm32 lowers it too, from one
`molt-codegen-abi` generator. Cranelift and wasm multi-value return N words. LLVM returns a
first-class struct. The exception protocol is the boxed entry's: the pending-exception byte,
read after the call.

**Callers.** A `Tuple` function gets two entries: the N-value body, and the existing boxed entry
as a generated wrapper that calls the body and builds the tuple. A call site uses `CallMulti`
only when its callee is bound at compile time and `tuple_scalarize` reads every item of the
result. Every other caller keeps the boxed entry and pays today's cost. Those callers include
callable values, reflection, callbacks, decorators, guarded method sites and C-API callers.

**What keeps the tuple.** A result that is stored, passed on, returned to a `Boxed` caller,
compared or tested for identity; a result bound to a name a frame observer or handler can read
(V4 materializes it there from the N values); an unbound or `Boxed` callee. Each is a per-site
choice of entry, not a refusal of the callee.

**Diagnostic.** Under `MOLT_TIR_TRACE_FUNC`, the trace prints one line per kept site:
`[TIR-MVR] FUNC (BlockId(b), i) kept boxed: REASON`. REASON names the callee binding (the site
record and HF-847), the escaping use, or the callee return that is not a tuple.
`opt_explorer refusals` tabulates these lines with partial escape's lines.

**Order.** The N-value entry needs a compile-time callee. In barnes_hut, `calculate_force`
recurses through a stage-4 method site: an inline class-version guard, then an indirect call of
the entry loaded from the site record. pprint's `self.format` is the same kind of site. So
HF-847's compile-time method binding lands first. The 1,997,908 `molt_call_func_owned` calls per
barnes_hut iteration are `math.sqrt`: they equal the `molt_math_sqrt` count, so HF-843 owns
them, not V6.

**Proof.** No new test. The existing differentials cover what can break: frame observers,
tracebacks through the callee, identity, an exception raised in the callee before the unpack,
and an arity mismatch on 3.12 and 3.15. Translation validation checks the rewrite. Measure
instructions retired and runtime calls per iteration before and after on barnes_hut, pprint and
SQLGlot, with `perf_instructions` and the census. SQLGlot is the no-regression cell.

**Budget.** About 400 lines of Rust: the fact pass 150, the primitive and its lowerings 150, the
wrapper entry 60, the diagnostic 20. `molt_unpack_sequence` stays for unproven sites.

**Prior art.** mypyc's `RTuple` (mypy, MIT license; ideas only, no code). It represents a
fixed-length tuple of known item types as a C struct, returns it by value from native
functions, and boxes it only in the Python-visible wrapper. Go's multiple return values give
the same calling convention. WebAssembly multi-value and Cranelift's multi-return signatures
give the backends' own form.

## Prior art

Graal's partial escape analysis and `VirtualObjectState` in frame states (Stadler et al., CGO
2014); HotSpot's escape analysis with scalar replacement and deoptimization-time reallocation;
LLVM SROA; PyPy's virtuals (Bolz et al., PEPM 2011); mypyc's value tuples (`RTuple`). Partial
dead-store elimination for the homes: Knoop, Ruthing and Steffen, PLDI 1994, as
`frame_home_placement` already applies it.
