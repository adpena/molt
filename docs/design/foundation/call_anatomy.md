# Call anatomy: why compiled Python runs like an interpreter, and the architecture that fixes it

> 2026-11-21 status: the Luau and Rust-source targets and the direct WASM backend named in this
> design are deleted. Shipped backends are Cranelift and LLVM; WASM builds through LLVM wasm32.
> Current authorities: `docs/design/foundation/call_anatomy.md` and `78_whole_program_type_flow.md`.


Status: accepted design, 2026-10-29, for ledger family J (runtime execution context), with I
(frames and exceptions), A (runtime-call ABI) and P (mid-end facts). Ledger rows: HF-185 (frame
cost, staged here), HF-561 (raise and catch) and the exception `__init__` descriptor row. Section 9
holds the programs and the method to reproduce every number.

Use the relevant stage row below for generated-code analysis, prioritization and
speed claims. Update the row when a stage or measurement changes. For compiler
latency use the [pipeline plan](../rust_compiler_pipeline.md) and active ledger
integration row. Use both when a change affects both costs.

## Stage status

Historical measurement on 2026-11-14, release native, macOS arm64, median user
time against managed CPython 3.12.16 (`-I`). Molt ran at 0.66x CPython over the
9 benchmarks of 100 ms or more and 0.81x over all 58 measurable on both sides.
Interpreter startup favors Molt in the 47 under 50 ms.

The bar is the native reference: instructions per iteration against C for the same loop. The
CPython ratio is the correctness oracle's companion, not the target. The 2026-11-14 figures come
from direct timing (each program built once with `molt build --release`, then one warm run and
five alternating samples per side, outputs identical); the 2026-11-09 figure (0.26x over 27) used
a different method, so the two are not a trend. Worst five, CPython time over Molt time:
bench_struct 0.115, bench_itertools_tee 0.136, bench_gc_pressure 0.163, bench_generator_chain
0.174, bench_descriptor_property 0.177.

| stage | state | landed | in flight | rows |
|---|---|---|---|---|
| 1 frame records | partial | per-statement line call removed on every backend (5014f2612f, 9c911e5ff8); the frame-record chain is the runtime's one frame authority (`frames/records.rs`, `ThreadRecord.frame_top`); a synchronous function pushes and pops its record inline on Cranelift, LLVM and WASM (`molt-codegen-abi` `frame_record`), and `molt_trace_enter_slot`, `molt_trace_exit` and `molt_frame_homes` are deleted; a proven synchronous entry can forward reads to its published SSA home view (section 4.3); a value that crosses a suspension rides in a frame slot one shared TIR pass places, for every backend (`lower_from_simple/frame_split.rs`; section 4.3, "Stateful frame values"); a generator, coroutine or async-generator resume links its task's persistent record inline and its suspension unlinks it, from one generator (`generate_stateful_frame_link`), and a stateful frame publishes no context: `gen_for` -24.1% instructions on LLVM, -23.0% on Cranelift (section 4.3, "Slice 2") | per-resume exception state and poll scaffolding (section 4.3, "Slice 2", what remains); no record for a leaf no observer can reach | HF-185, HF-261 |
| 2 thread-record state | partial | nested entry borrows custody, pending-exception byte inline (92f85fbfca, 821ca692c2); the recursion charge of every compiled Python call is inline from one generator (`thread_record::generate_recursion_*`), and the four runtime recursion entries are deleted (de182f8720, section 4.2); compiled code runs on a 1 GiB lazily committed program stack on every thread (d2d2ebd5d1, section 4.2); the per-thread exception state (handler and active stacks, baseline, last exception, raise flags) lives in the thread record, and activation enter/exit, depth alignment and the exception-stack ABI entries reach it through the execution context with no thread-local read (generator profile: `_tlv_get_addr` 67 samples, almost all exception state, before) | attached execution context (lane hf198-attached-context); SP stack guard in the prologue | HF-198, HF-205, HF-442 |
| 3 compile-time binding | partial | direct runtime calls (2c9c0c1493); typed literal IDs (1752480285); literal-table design (1f72bfa18a); module global slot tables and compiled global slot reads and stores on Cranelift, LLVM and WASM (lane module-slots; section 4.5); closed-world module attribute calls: a proven `m.f(args)` is one direct intrinsic call, `bench_math_numeric` -89.5% instructions on LLVM, -86.9% on Cranelift (section 4.5a); module globals as static cells for cell-eligible modules: a store is an inline swap, no runtime call, `bench_math_numeric` a further -62.1% on LLVM and -44.2% on Cranelift, `bench_method_defaults` -50.5% and -33.0% (section 4.5a); init-dominated cell reads are one load: `bench_math_numeric` a further -19.3% on LLVM and -17.2% on Cranelift (HF-846 slice 1, section 4.5a); list item reads and stores inline on every backend from one generator: `fannkuch_redux.py 9` -17.2% instructions on LLVM, -10.4% on Cranelift (section 4.5a, "List items"); a proven builtin called with plain positional arguments is one direct runtime call, no function object, name lookup or binder: `bench_itertools_tee` -81.4% instructions on LLVM; a proven pair loop steps and unpacks in one call with no new tuple: an `enumerate` loop -31.0%, phase C of `bench_dict_comprehension` -20.1% instructions on LLVM (section 4.5a, "Pair loops") ; keyword calls of proven callees bind at compile time into the proven positional call, and a keyword call of a known function that does not bind takes `molt_call_vector_owned` (HF-670 slice 1: `two_args(i, memo=None)` 7,134 -> 189 instructions per iteration on LLVM, 7,245 -> 271 on Cranelift; section 4.2, "Argument binding"). A positional call of a closure-free `func_new` result binds from SSA identity, with no eligibility check: a module-level `f(i)` loop 785.94 -> 684.01 instructions per iteration on LLVM, 855.07 -> 750.02 on Cranelift (section 4.2, "Captured functions and live defaults"). Public bisection reexports the private callables and shares CPython bounds and comparison behavior, 9,742.6 → 9,490.5 instructions per iteration on Cranelift (section 4.2). Canonical from-imports carry the captured function signature to the live-default binder, 9,744.7 → 6,702.6 instructions per iteration on the bisect Cranelift cell (section 4.2) | guarded call promotion design (HF-773 slice D); the late-TIR float `sqrt` (HF-843); compiled foreign cell sites (HF-845); stdlib cell eligibility (HF-844) | HF-507, HF-79, HF-200 |
| 4 inline caches | partial | method sites on Cranelift, LLVM and WASM: an inline class-version guard against a per-site record, a direct call of the recorded entry with up to two trailing defaults, `molt_load_method` and the thread-local method cache deleted (section 4.5, "Implementation (method sites)"); closed-world constructor sites: a proven `C(args)` allocates inline and enters the compiled `__init__` directly, `bench_struct` -73.5% instructions on LLVM, -73.3% on Cranelift (section 4.5, "Implementation (constructor sites)"); a proven field read or store is machine code on Cranelift and LLVM from one generator, `molt_codegen_abi::field_slot` (section 4.5, "Implementation (field slots)") ; constructor results stay exact when no code can assign `__class__` (`bench_struct` -29.4% on LLVM, -27.8% on Cranelift; section 4.5, "Exact construction results"); a property read on an exact receiver is the field load or a direct getter call, and `@property` and operators on instances no longer expose a class (`bench_descriptor_property` -98.6% on LLVM, -97.3% on Cranelift; section 4.5, "Closed-world properties"); a method call binds its receiver, and a method whose every entry binds an instance of one class compiles with an exact `self`, whose field accesses need no guard (`method_call` -79.1% instructions on LLVM, -70.0% on Cranelift; `78_whole_program_type_flow.md` 5.6); each sealed class carries a lifecycle plan, a plain instance holding no pointer frees outside the bounded-release frame, and an exact `object()` is never GC-tracked (`bench_struct` -39.3% instructions on LLVM, -37.7% on Cranelift; section 4.5, "Implementation (object lifecycle)", S1); a plain class allocates from its plan with no re-validation (`bench_struct` a further -54.2% on LLVM, -52.3% on Cranelift; S2); compiled code allocates and frees a plain instance inline and tracks a heap-class instance through the runtime's GC record (`bench_struct` a further -39.2% on LLVM; S3, S4); a proven `C()` compiles its plan in, and `type(x)` and the `object` reference are header and thread-record loads (`object()` probe -28.2% on LLVM, `bench_struct` -13.1%; S4b, S5); an instance holding references frees inline, its fields' references dropping first (`Pair` probe -67.3% on LLVM, -60.2% on Cranelift; S6); a class declaring empty `__slots__` constructs inline (`Plain()` loop -94.4% on LLVM; S7); a field read on an exact receiver carries the join of every store to that field, so a loop adds it as a raw int (`bench_descriptor_property` 61 -> 38 instructions per iteration on LLVM, 97 -> 60 on Cranelift; section 4.5a, "Field facts"); an unproven `for` loop over an exact list, tuple or unit-step range steps inline from one generator (`bench_generator_chain` -34.6% on LLVM; section 4.5a, "Sequence iterator steps"); `next` on a proven `itertools.tee` reader steps inline from one generator (`itertools_tee` C-bar cell 1,735 -> 424 instructions per iteration on LLVM, 1,796 -> 513 on Cranelift; section 4.5a, "Tee readers"); the missing sentinel is a thread-record load, and a `next` over a range is typed `int` (`itertools_tee` 424 -> 295 on LLVM, 516 -> 385 on Cranelift; section 4.5a, "Tee readers") | direct calls of methods resolved at compile time and inlining them (closed-world objects lane, HF-847; `GuardedFieldGet/Set` stay runtime calls where `self` is not exact); an identity test `type(x) is C` exposes `C` and keeps its class call (HF-971) | HF-202, HF-206 |
| 5 exceptions | partial | faster raise path (2c9c0c1493); normal try completion split from dispatch (87036f1ea6); builtin exception slot rendering (38dd361449); builtin handler class-code matching (S0); local transfer to shared dispatch (430daa171e); lazy-args rendering and exact-string integer parsing (stage 5, "Rendering and parsing in a handler"); shared builtin constructor projections and inline integer arguments (stage 5, "Typed constructor arguments"); a caught local raise stays virtual until an observer needs it: `bench_exception_heavy` 2,731 -> 310 instructions per iteration on LLVM (C: 318), 2,819 -> 385 on Cranelift (stage 5, "Virtual local exceptions"); normal try paths leave handler levels unopened until handlers execute, and synchronous with retains its type-resolved special-method pair across exits (HF-561, HF-1025). On the December 1 native LLVM witness the median fell from 10,628 to 328 retired instructions per iteration, against 1,403 on CPython 3.15.2 | handler-entry push (I2); typed readers for `repr(e)`, `e.args`, `type(e)`, `isinstance` | HF-561, HF-207, HF-906, HF-1025 |
| 6 unboxed loop carriers | partial | counted loops whose bodies branch get raw induction variables (2ddc51c3dc: `for i in range(N)` with an `if` in the body, LLVM 14.57G -> 2.09G instructions over 30M iterations, Cranelift 6.98G -> 5.06G); exact-int accumulators in any loop body are full-range raw carriers through loop versioning with exact transfer (`checked_int_loops`, HF-857 slice 1: the same loop 2.09G -> 1.72G, no tag guard or reference count left in the fast loop); an innermost loop writes its frame homes and location word only where a reader can run, home stores that box nothing are nothrow and lose their checks (`frame_home_placement`, section 4.7: `while_counter` 32.0 -> 17.0 instructions per iteration on LLVM); a loop over a function-built tuple runs one body per item and a range loop is counted by its iterator's producer, so a fused `chain(range(a), range(b))` runs counted inner loops (`bench_generator_chain` 262 -> 103 instructions per element on LLVM; section 4.5a, "Fused tuple loops and range loops by producer"); an accumulator that enters a loop boxed is tested once at the entry and the fast loop carries its payload (103 -> 35 with the builtin-iterator bracket pruning and the retired spliced poll; section 4.5a, "Fused counted loops") ; a release of a binding that holds only exact builtin scalars is no frame reader, so the fused loop writes its homes on cold paths (35 -> 28; section 4.5a, "Builtin-scalar joins release no finalizer") | the per-element spliced-frame observed test and the poll-address reload | HF-229, HF-857, HF-866, HF-847 |
| 7 TIR inlining | partial | proven guarded calls are static call-graph edges, and a body no observer can reach links no frame record, so the inliner splices a nothrow type-flow clone on LLVM (`78_whole_program_type_flow.md` 5.5); a home whose binding joins raw scalars at a block, as a versioned loop's exit does, gets a block parameter in the spliced copy (`spliced_frames.md`) | inline frames for callees that can raise (HF-824); Cranelift (late stage, HF-821) | HF-773, HF-824 |

Outside the call path, contained runtime-library costs dominate some of the worst cells (measured
2026-11-09 against the same baseline, symbolized `sample` profiles; each attribution checked against
the benchmark's source and a self-time breakdown by module):

- The cycle collector tracks containers in sharded, address-keyed `HashMap`s behind mutexes
  (`object/gc.rs`). Every container allocation and free takes a shard lock and a hash insert or
  remove (`gc_admit_membership`, `gc_untrack`). In `bench_struct`, a `Point(0, 0)` construction
  loop at 0.09x, the `gc` module holds 11% of self samples and mutex lock/unlock another 10%
  (callers not yet attributed); allocation and release hold about 30%. Every young collection
  copies the whole registry to filter by generation (`snapshot_registry`: most of `gc_pressure`,
  0.03x). HF-816 (b5e597ede) now keeps each generation's exact member list beside the registry,
  as CPython keeps one list per generation: `bench_gc_pressure` 12.8-13.6 s to 3.5-4.1 s
  (interleaved A/B, user time); the rest is the collection itself (HF-671). HF-816 phase 2 then
  replaced the registry with an intrusive GC head per container and per-runtime member lists
  (`generational_gc_authority.md`, "Membership representation"): track and untrack take no lock
  and no hash. Instructions retired, main ec4f533d1 to the lane, LLVM: `fannkuch_redux.py 9`
  -9.3%, `bench_struct` -6.0%, `bench_gc_pressure` -10.5% (user 4.34 s to 3.09 s); tracking
  frames fell from 12.2% to 4.0% of `fannkuch_redux` self samples. `bench_struct`'s remaining
  mutex samples come from `ClassLookupCache::lookup` and `runtime_callable_target_ptr`, not GC.
- `weakref_native` (0.05x) is not a registry cost: its symbolized profile spends 19% of self
  samples in native-call binding (`call::bind`) plus descriptor binding, thread-local reads and an
  allocation per call; the global weak-reference registry is under 4%. It belongs to stages 3 and 4.
  HF-817.
- The historical `struct.pack("<ii", i, i + 1)` profile measured 44,669 instructions
  against 1,627 in CPython (section 0). Since `da8d4a6adf`, the serial runtime uses
  compiled field plans in a bounded per-thread cache and reads immediate integers and
  booleans directly. `Struct` still passes the format text on every call. The current
  costs of dispatch, plan lookup and the remaining numeric conversions need a fresh
  profile. HF-818.

The collector and `struct` costs need their own fixes and wait for no stage. Inside the call path the same profiles show frame
push and release (`take_invocation_namespace`, `FrameEntry::release`) at the top of method-heavy
code (stage 1) and traceback location decoding (`LocationRows`) at the top of `exception_heavy`
(stage 5).

**Where the time goes in the worst cells (2026-11-15, macOS arm64, LLVM, release, shipping
runtime profile; `tools/opt_explorer.py profile` on the loops scaled 10x).** Compiled code holds
2.4% of `bench_struct` self samples (258 of 10,954) and 5.1% of `bench_descriptor_property`
(256 of 5,039); the runtime holds the rest. Per iteration, instructions retired against the C
reference:

| benchmark | per iteration | C reference |
|---|---|---|
| `bench_struct` (`Point(0, 0)`, two field stores) | ~18,400 | ~30-50 |
| `bench_descriptor_property` (`total += box.x`) | ~6,780 (88 since "Closed-world properties", section 4.5) | ~2-3 |
| `bench_generator_chain` (one yielded element) | ~3,500 (2,973 on 2026-11-16; 2,013 after section 4.3, slice 2) | - |
| `bench_exception_heavy` (one third raise) | ~8,100 | - |

`bench_struct` buckets: attribute access 27.6%, allocation 18.7%, call dispatch 16.7%, refcount
7.8%. The construction is generic (`molt_callargs_*`, `molt_call_bind_ic_owned`, then
`construct_regular_class`, a bound method for `__init__` and an argument tuple on every call),
and every field store is a runtime call: `main` uses `molt_set_attr_object_ic` because it does
not know `p` is a `Point`, and `Point.__init__` uses `molt_guarded_field_set` even though the
frontend proved the layout. `bench_descriptor_property` spends 52% in attribute access: the
property read takes the generic lookup (`attr_lookup_ptr_with_mode`, descriptor binding, a
vector call of the getter, SipHash in the lookup path). The fixes are named: constructor sites
(HF-847), guarded field sites inline from one generator with the guard dropped where no writer
exists, and a closed-world property read that calls (then inlines) the known getter.

The P0 compiler program since 2026-11-14 is whole-program type flow and specialization (HF-847,
`78_whole_program_type_flow.md`): facts cross calls, one body per argument-type context. Stages 6
and 7 consume its facts; stages 1 and 2 remove the per-call costs that remain after it.

## Why Molt is slow: five causes and their owners (2026-11-09)

1. Generated code is call-threaded: every operation enters the runtime. Stages 1-7 below.
2. Correctness and custody hardening made each runtime entry heavier before inline fast paths
   existed to skip it. Stages 2-5 (HF-198, HF-205).
3. Fast paths are hand-written instruction emitters, one family per operation shape
   (`molt-codegen-abi`, 21,691 lines on 2026-12-06). The optimizer cannot fold an emitter
   against site facts, and the runtime's Rust function is a second copy of the semantics. There
   are two backends, Cranelift and LLVM; WASM comes through LLVM. End state (owner,
   2026-12-06): each operation is one TIR body over a small primitive set, the same body is the
   out-of-line entry and the inline candidate, backends lower only the primitives, and emitter
   lines only decrease (HF-821).
4. Effort went to process: in one measured week, 82 of 656 commits touched the compiler, runtime
   or differential tests. Family S owns presubmit cost (HF-801 and the consumer gate).
5. Nothing tracked performance per landing, so regressions such as the cycle collector's landed
   unseen. Family E (HF-222, HF-185, HF-616).

## Backend lowering: what is shared, what is not, and the order to fix it

Cranelift AOT/JIT and LLVM native/wasm32 share the terminal TIR function walker.
Entry arguments, frame ownership, operation dispatch and CFG edges use one authority.
The builders select instructions and materialize the target ABI.

The following survey describes the original state and the migration it motivated.

The TIR, the SimpleIR passes, the module phase, the runtime, the refcount algorithm and the
generated ABI tables are shared. Op lowering is not: Cranelift (57k lines) and WASM (100k) lower a
SimpleIR copy rebuilt from TIR; LLVM (27k) lowers TIR. Each writes its own guarded call, NaN-box
integer helpers, truthiness, poll, exception check, frame enter and location store. On the
2026-11-09 survey LLVM had no guarded direct call and no tag-check integer lane, so it ran 17-28%
slower than Cranelift on calls (`bench_fib` 0.30 against 0.235 s, interleaved, release, macOS
arm64); the late stage now gives LLVM the integer lane (status below). Evidence:
logs/agents/backend-sharing-survey.md; design: logs/agents/shared-lowering/design.md; row HF-821.

End state (2026-11-09 re-plan, owner: engineer for the optimal end state, no transitional debt):
final typed TIR is every backend's input (doc 77 section B). A late lowering stage of TIR itself, in
the same graph, is the single place that chooses representation (stage 6) and expands every fast
path (stages 1-5) into typed primitive ops plus cold `CallRuntime(RuntimeFn)` edges, so SCCP and
value facts remove repeated tag tests and hoist invariant checks. Each backend only selects
instructions; NaN-box primitives come from one shared primitive generator in molt-codegen-abi. The
SimpleIR rebuild, the re-lift sites and the name-keyed representation plan that Cranelift and the
WASM op loop read are deleted as each backend moves.

Order: (0) typed runtime calls: one generated `RuntimeFn` per runtime entry (landed 3cbf168b9);
(A) land the finished slices; (B) design the late lowering stage of TIR (settled 2026-11-10);
(C) the integer lane through late TIR on LLVM and WASM, measured; (D) the remaining fast paths as
late-TIR expansions, deleting backend copies, with Cranelift moving to final TIR; (E) stages 4, 6
and 7 on TIR only.

**P0 (owner, 2026-11-11): the codegen foundation comes before more fast paths.** Since C1, the
late stage has gained fast paths for LLVM only (float, multiply), while Cranelift and WASM keep
their own copies; each optimization added a third and fourth implementation, and the copies
disagreed (Cranelift treated a stale pending-exception byte as an exception). No new fast path is
written per backend until the foundation below exists; optimization briefs are rescoped as
late-TIR expansions. The foundation is what rustc (`rustc_codegen_ssa`: one backend-generic walker
over a `BuilderMethods` trait that LLVM, Cranelift and GCC implement) and Zig (one IR; release and
WASM through LLVM) do:

1. Semantics once: every operation's meaning is a late-TIR expansion into the closed final-TIR
   primitive set. A runtime call is a cold edge, never the fast path; a name is never matched,
   and no new name-keyed runtime path is added (owner, 2026-11-11): globals read typed slots,
   attributes compile to shapes and slots.
   Representation: raw by default. A value whose type is proven stays a machine `i64`, `f64` or
   pointer in registers and is boxed only where it escapes to a place that must hold any type
   (an unknown callee, a heterogeneous container, the C API). Boxing costs tag tests, conversions
   and often a call on every use; the measure of a lowering is the instructions it leaves.
   A nonescaping string split field uses the original string and one span.
   The split scan publishes its byte bounds and code-point count to compiler
   scratch. Consumers carry those values in registers. Length reads reuse the
   count and literal equality compares the borrowed bytes. Ordinal reads use
   the same index coercion as ordinary string access and retain the source
   string through index callbacks and exception handling.
2. One codegen walker over final TIR, generic over a builder trait (word ops, loads and stores,
   blocks and branches, block parameters, calls by `RuntimeFn`). `WordBuilder` and `FrameBuilder`
   in molt-codegen-abi are its first parts. Cranelift and LLVM implement the trait and nothing else.
   Design and migration (W1 walker, W2 LLVM families, W3 Cranelift switch):
   [codegen_walker.md](codegen_walker.md).
3. WASM through LLVM's `wasm32` target from the same walker. Done 2026-11-16: `--target wasm`
   compiles through LLVM's wasm32 target, and the hand-written WASM code generator is deleted,
   not migrated.
4. Test stubs of the runtime are generated from `RuntimeFn` or are the real runtime; hand-written
   stub runtimes in test strings copy entry names and drift (HF-831).

Foundation order, by duplicate code each step deletes: delete WASM `lir_fast` (10,246 lines,
admitted only by a function-name substring no producer emits); the LLVM `wasm32` spike; the
builder trait and walker with LLVM as its first implementation; Cranelift onto final TIR. Both
native backends already call runtime entries only by typed `RuntimeFn`, decoded once at the TIR
lift ([typed runtime imports](typed_runtime_imports.md), 2026-11-12). Measured reason the order matters (2026-11-11, LLVM release,
macOS arm64, instructions retired, managed CPython 3.12.16 -I): the worst gaps are fannkuch 8.2x
CPython (27.0 G excess; below CPython's count since HF-837, below), `bench_method_defaults` 2.9x (16.4 G), `bench_math_numeric` 5.6x (6.8 G),
mandelbrot 4.7x (6.6 G), `bench_dict` and `bench_list` 2.3x; their buckets (object lifecycle,
container access) are fast paths every backend needs, so each is written once on the foundation.

Status (2026-11-10): C1 landed (229180b0b): one set of NaN-box word generators in molt-codegen-abi
(`word.rs`, `boxed_word.rs`), LLVM's copies deleted. C2 landed (077d6de6b): the stage
(`run_late_lowering`, spec 0100) expands integer `+`/`-` on boxed words for LLVM; LLVM's seven
string runtime-name matches for numeric fallbacks are deleted. `bench_fib`, LLVM release, macOS
arm64: 8.77 to 8.53 billion instructions retired (-2.7%, VERIFIED, three interleaved runs per
binary, output identical); molt_diff on 13 integer programs passes native 13/13, LLVM 13/13, WASM
12/13 (the one failure was HF-826, fixed on main). C3 landed (8763d0b60): truthiness of bool and
inline-int words without a runtime call. C2b and C4 (HF-821 lane): a boxed operand with a literal
(`n - 1`) tests only the boxed word; `==`, `!=`, `<`, `<=`, `>`, `>=` compare inline payloads; the
fifth primitive `BoxInlineInt` boxes a window value without raising; the stage now runs after the
terminal type refinement, so an expanded int keeps its `I64` type. `bench_fib`, LLVM release,
macOS arm64, against C3: 8.40 to 7.57 billion instructions retired (-9.9%, VERIFIED, three
interleaved runs per binary, output identical); user time 0.25 to 0.23 s, below Cranelift's 0.235 s
(row above). Next: C5 `Mul` with a cheap exact test; list index and store fast paths (fannkuch's hot
path); WASM moves once the stage covers its lane parity checklist. C6 (2026-11-12): mixed int and float
operands take two arms that convert the inline-int payload exactly (`IntToFloat`), and true
division (`Div`) computes in F64 on every arm; two ints divided by zero leave for the runtime,
which raises the int message. `spectral_norm` (whose `eval_A` divides ints and adds a float and an
int), LLVM release, macOS arm64, instructions retired, min of 2: 11.50 to 8.27 billion (-28.1%,
output identical), below Cranelift's 9.58 billion; `bench_float`, `nbody` and `mandelbrot` within
0.13%. Cranelift keeps its backend-local mixed paths until it consumes final TIR.

fannkuch list lifecycle (2026-11-12, HF-837). The 8.2x gap was the runtime, not the call path: a
symbolized profile of `fannkuch_redux.py 10` on main (LLVM release, 9,165 self samples) held list
destroy 27.0%, allocation 17.4%, slicing 12.4%, index get/set 8.6%, range and list iteration
6.6%, GC membership 4.1% and compiled code 1.6%. The general causes are fixed once for every
backend:

- Destroy: a terminal release built an edge sink, counted its capacity by walking the payload,
  and detached every item, for a list of inline ints with nothing to release.
  `heap_lifecycle::terminal_retirement` classifies the object from its header (no C view, weak
  reference, scheduler retain, sidecar or owned class edge). An exact list or tuple, a call's
  argument builder and a bound method then release their owned words in place, in their kind's
  detach order (`release_owned_in_place`; a list last to first, CPython's `list_dealloc`); a slice
  or range of non-heap words frees its storage directly. Every other
  object keeps the edge sink, and a list's items travel in it as one typed `ListItems` resource,
  as dict and set rows do, so the census never walks them (2026-11-14, runtime review finding 3).
- Slicing: every slice bound became a `BigInt` (`DecodedSlice`); an inline int now stays an
  `i64`. A list slice copied the whole list, built an index vector, then copied again;
  `seq_access::snapshot_slice` copies only the selected items into the new list's own backing. An
  equal-length slice store of non-heap words overwrites in place.
- Index get/set: `index_impl` and `store_index_impl` serve the exact builtin containers first, on
  one header load: an exact list at an inline int in range is one locked bounds check and load or
  one item replacement, and an exact dict goes straight to its table.
- Parallel assignment `a, b = x, y` no longer builds and unpacks a tuple: the values evaluate left
  to right, then the targets, as CPython compiles it.

Release, macOS arm64, instructions retired and user time, minimum of 7 interleaved runs against
main 49242cd306 built in its own worktree, output identical: `fannkuch_redux.py 9` LLVM 27.75 G to
18.77 G (-32.4%, 0.95 to 0.63 s), Cranelift 28.03 G to 19.14 G (-31.7%, 0.96 to 0.65 s); managed
CPython 3.12.16 -I runs it in 3.97 G and 0.16 s. `bench_list` LLVM -7.4%, Cranelift -5.6%;
`bench_dict` LLVM 0.0%, Cranelift +1.0%. The same profile on the lane (LLVM, 5,995 self samples
against 9,165): list destroy 18.0%, allocation 18.9%, slicing 11.8%, index get/set 10.1%,
iteration 9.9%, GC membership 6.0%, compiled code 2.3%.

The flip `perm[:k + 1] = perm[k::-1]` is the TIR pass `slice_reverse` (after SCCP, every backend):
a `StoreIndex` whose value is an `Index` of the same SSA list by a step -1 slice becomes one
in-place reverse when the bounds name one range. Each bound decomposes into a base value plus a
constant offset through copies and `Add`/`Sub` of int constants, and the target's offset must be
the source's plus one (or both None), so `seq[:k + 1] = seq[k::-1]`, `n = k + 1; seq[:n] =
seq[n - 1::-1]`, `seq[i:j] = seq[j - 1:i - 1:-1]` and `seq[:] = seq[::-1]` qualify and a near
miss does not. The pass emits `list_reverse_slice(seq, start base, offset, stop base, offset,
shape)`, a shared boxed runtime call every backend lowers from the generated table, before the
statement's chain of blocks: the kernel reverses in place for an exact list without a C view whose
bases are inline ints and whose bounds are `>= 0`, and otherwise declines to the statement as
written. A shape whose proof is missing is reported under `MOLT_SLICE_REVERSE_REPORT=1`. Release,
macOS arm64, minimum of 7 interleaved runs against main 388c6de982 in its own worktree, output
identical: `fannkuch_redux.py 9` LLVM 18.76 G to 3.63 G (-80.7%, 0.65 to 0.12 s), Cranelift
19.13 G to 4.09 G (-78.6%, 0.67 to 0.14 s), below CPython's 3.97 G and 0.16 s; `bench_list` and
`bench_dict` within 0.3%. Profile (LLVM, 1,216 self samples against 9,165 on ee6d276030): list
destroy 11.9%, allocation 16.4%, slicing and the in-place reverse 14.9%, index get/set 20.0%,
iteration 1.5%, GC membership 3.4%, compiled code 9.8%. What remains is the call-threaded shape:
`for r in rxrange` iterates a range object through the runtime, and `perm1[:]` allocates a list per
permutation; these move to the codegen foundation as compiled list and range primitives. List
item reads and stores now compile inline on every backend (section 4.5a, "List items").

WASM through LLVM's wasm32 target (spike 2026-11-11; owner P0 2026-11-15). Status 2026-11-16: LLVM is the one WebAssembly code generator. `--target wasm` admits only `--backend llvm` (auto selects it), a wasm32 program is a native job that names its triple, and the hand-written WASM code generator (its crate, SimpleIR pass pipeline, `TargetKind::Wasm` and WASM-only environment) is deleted; git history keeps it. Open: app code size (HF-859) and build latency (HF-861). The history below compares LLVM with that deleted generator ("the old generator").
LLVM's wasm32 target compiles final TIR into a relocatable object that wasm-ld links against
the runtime's relocatable module with no import signature mismatch. On Node, all five spike
programs print CPython 3.12.16's output. Against the old generator (same IR, runtime, wasm-ld
flags and wasm-opt pipeline; interleaved medians; macOS arm64): `bench_fib` 0.68 to 0.39 s and
17.0 to 10.4 billion instructions retired, `bench_calls` -16% and `bench_sum` -18% instructions,
nbody 200000 steps 1.65 to 1.48 s; startup-bound runs are equal. Costs: linked size +12% on
small programs and +72% on nbody, and backend compile 22 s against 0.6 s (nbody 250 s against
6 s). Native LLVM takes 11 s on the same IR, so compile cost belongs to the LLVM lane, and
wasm32 object emission is about 2x aarch64's. Blockers, in order: (1) the wasm32 runtime maps
callable keys to an app-filled reserved table region, which wasm-ld cannot fill; resolving keys
through the runtime's own table, as native does, fixes it, and the old generator passed on that
runtime too (HF-699 K1 remainder); (2) `tools/wasm_link_*.py` edited the old generator's object
shape and must admit a standard object; (3) split runtime needs a PIC side-module link (LLVM uses
the shadow stack) and the `molt_runtime` import namespace; (4) compile latency needs the stdlib
object cache and parallel module codegen. Then `--target wasm` moves to LLVM and the WASM op
lowering, the reserved region, the app-owned `molt_call_indirectN` and `molt_isolate_import`
and the object surgery in the link tools are deleted. Evidence:
logs/agents/lane-llvm-wasm32-spike/notes.md; prototype commit 47b9c06ac3 (branch
proto/llvm-wasm32-spike in worktree slot-02, not landed).

Slices (lane foundation/wasm-via-llvm; each lands complete, the cut-over carries its deletions):

1. Blocker 1, closed by HF-699 E2 (b658a6917d): reserved runtime callables are keys on every
   target and no WASM table reserves a runtime region. LLVM objects need no table base.
2. Slice A, the linked cell (landed 2026-11-15): `--target wasm --backend llvm` compiles through
   LLVM's wasm32 target and links a standard relocatable object. Before, the old generator ignored
   the flag. The LLVM lane takes a typed `LlvmCodegenTarget` (host or `wasm32-wasip1`: triple, data
   layout before lowering, generic CPU without reference types, static relocation). The wasm32
   object owns what the old generator's object owned: the exported `molt_main` bootstrap (resolver,
   module registry, `molt_runtime_init`, all by `RuntimeFn`), the app halves of
   `molt_call_indirectN` and `molt_isolate_import`, and the attached-context custom section
   (`!wasm.custom_sections`). Two pointer-width faults are fixed (the resolver's `usize` length;
   8-byte module registry slots). The link tools find a standard object's public functions and
   `molt_call_indirectN` definitions by linking symbol when it has no export section, and inject
   no export adapter into it: wasm-ld exports each app-export contract target under its own
   symbol. The split runtime refuses early. Measured 2026-11-12 (macOS arm64, Node, interleaved medians, output equal
   to CPython 3.12.16 `-I`; instructions retired, old generator to LLVM): `bench_fib` 16.70 to 9.12
   billion (0.67 to 0.35 s), `bench_calls` 10.50 to 7.39 billion, `bench_sum` 6.80 to 5.59 billion,
   nbody 200000 steps 46.09 to 41.23 billion (1.82 to 1.66 s). Linked size +15% on the three small
   programs and +80% on nbody (13.5 to 24.3 MB). Build cost is the open problem, measured on a
   loaded host (load 10-20), wall seconds, cold (new cache root) / warm (one-line edit): `bench_fib`
   172/42 against 420/141 (cold without a 243 s backend rebuild), `bench_sum` 83/75 against 153/101,
   `bench_calls` 90/196 against 338/189, nbody 245/89 against 1115/915. nbody's warm LLVM build
   spends 436 s in the backend, 249 s in wasm-opt and 188 s in the link's fact scans, and the LLVM
   backend daemon reached 27.6 GB RSS. At that cost a differential run times out: 1-in-8 and 1-in-40
   samples of the `basic` lane timed out per build (600 s, then 1200 s) or hit the run's 34.7 GB RSS
   guard; `descriptor_dispatch_mutation` passed and `generator_finally_return_lifetime` fails in the
   TIR exception-region verifier as on native (HF-215). 2026-11-15 on main 340f8c3b06 (34-file
   `basic` sample, 4 jobs, dev profile): `hello` with a class, f-string, dict and caught
   `KeyError` prints CPython's output; one program passed, `closure_cell_sharing` fails as on
   native LLVM (HF-295 class b), four builds hit the 600 s timeout and the LLVM daemon reached the
   31 GB RSS guard. A one-line edit rebuild of a small program takes 187 s on LLVM against 93 s on
   the old generator (load 8; release: backend 35 s, link 37 s of which wasm-opt 25 s). The
   full-lane comparison waits for slice B.
3. Slice B, compile latency (blocker 4). Slice A's warm edit-and-rebuild of `bench_fib` takes
   141 s on LLVM against 42 s on the old generator (machine under load; backend compile 39 s, link
   78 s, of which the link's WASM fact scans take 47 s and wasm-opt 24 s). Plan: compile wasm32
   through the native application artifact path (the shared stdlib archive and parallel batch
   workers, wasm-ld reads the archive), derive the LLVM target from the target triple instead
   of a separate entry, and stop the fact scans the old generator's object shape needed.
   First half done (2026-11-15). The CLI sends a native job with the `wasm32` triple;
   `CodegenTarget::from_target_triple` selects LLVM's wasm32 target, and the job partitions the
   stdlib into the shared stdlib archive, cached by its key and built by parallel batch workers.
   The application object (`WASM_OBJECT` contract) carries the WASM entry, resolver and
   registry; the stdlib archive (`WASM_ARCHIVE`: a GNU archive whose every member is a
   relocatable wasm32 object with a `linking` section) joins the link whole (`--stdlib-archive`).
   Program metadata declares a body another object defines by its exact linkage ABI row: the old
   placeholder `(ctx) -> i64` made wasm-ld refuse module initializers that return void. The
   frontend lowers an LLVM-WASM program as it lowers a native one (phis on, 1400-op module
   chunks); the phi-free 2000-op shape belonged to the old generator alone. LLVM refcount sites
   past 512 per function call one `noinline` copy of the transition: the always-inlined release
   ran at 10,164 sites in `pathlib__molt_module_chunk_3` and grew it from 91 to 392 thousand IR
   lines after O3, so that one wasm32 batch worker took 265 s and 16 GB (55 s on aarch64); with
   the budget it takes 17 s and 1.4 GB. Measured (macOS arm64, load 5-9): a cold dev build of a
   builtins probe takes 149 s at 9 GB peak (over 600 s and 19 GB before; backend 57 s, link 31 s);
   a warm one-line edit of a small release program takes 36-60 s, against 93 s on the old generator
   and 187 s for slice A. On a 34-file `basic` sample (4 jobs, dev) 29 pass and five fail, each of
   them also on native `--target llvm` (`closure_cell_sharing` HF-295 b; `float_protocol`, whose
   `catch_warnings(record=True)` records nothing; `parity_numeric_edge_cases`;
   `imported_intrinsics_callable_smoke`; `async_resume_loop_invariants`); peak 10.6 GB, no
   timeout. These LLVM-lane failures gate the default switch. 2026-11-15: two of them were
   test errors, not compiler defects, and both also failed on native Cranelift.
   `parity_numeric_edge_cases` asserted CPython's identity of a fresh NaN, which the verified
   subset contract leaves to the implementation (HF-849); `imported_intrinsics_callable_smoke`
   compared Molt's native-builtin resolver with the CPython-only `src/_intrinsics.py` shim's
   Python function. Both now assert only the shared contract and pass native and LLVM.
   `async_resume_loop_invariants` is a real LLVM defect: every `async for` over an async
   generator lets StopAsyncIteration escape on native `--target llvm` (Cranelift passes), while
   explicit `await g.__anext__()` in `try/except StopAsyncIteration` works. The loop's catch is
   `_emit_await_anext(has_default=True)` (`EXCEPTION_LAST_PENDING`, `EXCEPTION_MATCH_BUILTIN`,
   `EXCEPTION_CLEAR` under a suppressed check region). Root cause (2026-11-15): the handler
   routing is right; the truth test of the match result was not. LLVM branches on a boxed
   condition through `molt_is_truthy`, which returned false whenever any exception was pending,
   so the handler saw `True` as false while its own StopAsyncIteration was still pending and
   never cleared it. Cranelift tests the bool tag inline and never called it. The runtime now
   reports only an exception its own test raises (`async_for_handler_truthiness`). A `Bool` op and a conditional branch now share one LLVM truth test
   (`truth_bit`). Routing boxed branch conditions through the C3 truthiness expansion would
   need the branch's truth test modeled as an exception source: a raising `__bool__` in a
   branch on a boxed condition is not checked today (inserting `Bool` ops broke
   exception-region verification in `os.path.join`).
   Second half done (2026-11-15): the lean link. `tools/wasm_link.py --standard-object` admits
   the inputs as before and hands the link to `tools/wasm_object_link.py`: one wasm-ld command
   (the app object, the whole stdlib archive, the relocatable runtime member; exports are the host
   ABI, the app's compiled entries and the contract's user exports) and wasm-opt, with no fact
   scan, object surgery or runtime preflight relink. Measured (load 12-29): a warm one-line release edit of `bench_fib`
   takes 30 s, of which wasm-ld 0.07 s and wasm-opt 11.8 s; the module surface matches the old
   link's. A split runtime, captured link inputs, native extension objects and freestanding
   targets are refused with a diagnostic until slice C and its successors.
4. Slice C, split runtime (blocker 3): a PIC side-module link that imports `__stack_pointer`,
   `__memory_base` and `__table_base`, and the `molt_runtime` import namespace; then the
   browser and Cloudflare products. Done (2026-11-15): every LLVM wasm32 object is PIC and names
   `molt_runtime` for its runtime imports (one object serves both links); a split build links the
   app as a side module (`tools/wasm_object_link.py`, compiler-rt builtins linked in) beside the
   trusted shared runtime member, which exports `__stack_pointer`. Every split app is a side
   module; Node, the browser host, the browser embed, the split worker and
   molt-wasm-host place it with one rule (`placeSideModule` in loader_bridge.js,
   `place_side_module` in molt-wasm-host): grow memory for its data (the runtime allocator never
   hands out host-grown pages), grow the table, bind `molt_runtime` imports to the runtime's exports
   directly (no host adapter), resolve GOT.mem and GOT.func against the runtime's exports (a
   function address reuses the runtime's own table slot), then run its data relocations and
   constructors. The LLVM `molt_main` returns one boxed word, the host ABI every host checks.
5. Slice D: the runtime calls compiled function pointers directly on wasm32, as on native.
   Done: the runtime calls an app poll through its own pointer (2026-11-15, 4b63aae43e), and
   2026-11-16 deleted the app-owned indirect-call import family, the table attestation and every
   host's indirect dispatch with them (no producer was left). `molt_isolate_import` stays: the
   runtime's module table still calls it on wasm32.
6. Cut-over: `--target wasm` selects LLVM; the WASM op lowering, its word builders and float
   guard, and the WASM-object surgery in `tools/wasm_link_*.py` are deleted.

## Whole-pipeline structure (mapped 2026-11-10)

The backend view above understates the problem. One function passes through these stages
(VERIFIED by file:line reading; the evidence map is in logs/agents/pipeline-map/):

    Python: discover (parse 1) -> parse 2 -> sema -> visit -> Python mid-end -> serialize to
      SimpleIR (identity = variable-name strings) -> msgpack lease
    Rust:   9 SimpleIR passes -> lift to TIR -> 27 TIR passes -> module phase ->
      project back to SimpleIR (Cranelift, WASM) | TIR (LLVM)

Structural defects, each with its owner:
1. Three optimizers for one fact family: the Python mid-end, nine Rust SimpleIR passes and the
   TIR passes. Constants fold in four places, check_exception is removed in three, megafunctions
   split in Python and twice in Rust. Owner HF-773 (retire the Python mid-end, then the SimpleIR
   passes into TIR).
2. Round trips instead of one IR: TIR is lowered back to SimpleIR at four sites and re-lifted at
   three; the representation plan lifts again and reruns the whole TIR pipeline on a clone
   (representation_plan.rs:360-383), so a function with a try block is optimized twice. Owner
   HF-821: final TIR as every backend's input deletes the projections.
3. Identity spelled as strings: a value is its variable name on the wire and in the Python
   mid-end; TIR ops carry `_simple_out`, `_var` and `_type_hint` string attrs; the representation
   plan is keyed by name and drops a fact when two values share one; the WASM LIR lane is chosen by
   a function-name substring; Cranelift names 380 runtime entries by string (329 already in
   RuntimeFn). Owners: HF-822 (front end emits TIR with typed ids), HF-821 (backends on final TIR).
4. Build choices do not reach codegen: `TargetInfo.profile` is always ReleaseFast
   (target_info.rs:349); LLVM is always O3; the Cranelift opt-level branch that the profile should
   select can never run; `molt run` defaults to dev while `molt build` defaults to release; choices
   cross into Rust as environment variables (757 of 765 registered variables affect output). Owner:
   a typed build plan carried to every consumer (new row).
5. Refusals are late: native, LLVM and WASM panic on an unsupported op; no shipped backend uses
   early, diagnosed target admission (the Luau and Rust targets that did were deleted 2026-11-12,
   the MLIR target on 2026-12-06, HF-830). Owner: one admission for every backend (new row).
6. Facts lost between stages: Python's exact_class is never serialized; the name-keyed escape
   pass that set `stack_eligible` was deleted; its Cranelift consumer and the field went with it
   on 2026-11-18 (TIR scalar replacement is HF-682). Owners: HF-822 and HF-821 remove the stage boundaries that drop them.

What an Astral-grade design does instead, and where Molt is going: parse once (Ruff), one semantic
model (ty), emit typed IR with dense typed ids, optimize once in Rust, and lower once to machine
code without a round trip. Every row above retires a piece of the current chain; none adds a
stage.

## 0. Summary

**Finding.** Molt's native code is a call-threaded interpreter. A compiled function is a sequence
of calls into the Rust runtime. Each call re-derives the execution context from thread-locals and
does one Python-level bookkeeping step: push a frame, store a local into a frame home, set the
line, set the column, look up a global by its string name, admit a call, charge the recursion
counter, poll for async work, change a reference count. CPython 3.12 does the same steps inside one
function with the thread state in a local variable, frames on a bump-allocated data stack, and
caches inside the bytecode. So Molt pays more per Python-level step than the interpreter it should
replace.

**Headline numbers** (macOS arm64, release profile, origin/main `fa784d0c77`, CPython 3.12.15 on
the same host; instructions retired per unit with startup subtracted):

| unit | Molt | CPython | Molt / CPython instructions | wall speed vs CPython |
|---|---:|---:|---:|---:|
| Python call, `total = add(total, i)` | 3,623 | 866 | 4.2x | 0.24x |
| `fib(30)`, per call | 4,346 | 520 | 8.4x | 0.15x |
| `for i in range: total += i`, per iteration (inline int) | 361 | 521 | 0.7x | 1.25x |
| same loop when `total` exceeds 47 bits (heap int) | 2,377 | 521 | 4.6x | 0.20x |
| `p.x = i; total += p.x`, per iteration | 1,736 | 614 | 2.8x | 0.38x |
| `total = c.inc(total)` method call | 4,697 | 832 | 5.6x | 0.18x |
| `Point(0, 0)` + 2 stores (perf-gate `struct`) | 27,001 | 2,474 | 10.9x | 0.08x |
| `struct.pack("<ii", i, i + 1)` | 44,669 | 1,627 | 27.5x | 0.026x |
| `raise ValueError("x")` caught | 210,274 | 2,038 | 103x | 0.006x |

The one loop where Molt wins (inline-int sum) still costs 361 instructions for one add. A
compiled loop needs about 4.

**Top three structural causes.**

1. **Frames are eager and runtime-owned.** Every compiled function pushes a `FrameEntry` onto a
   thread-local `RefCell<Vec>`, retains code, globals and builtins, takes an invocation namespace,
   borrows a homes array, sets an argument-zero context, mirrors each local into its home, and
   writes the line and column through runtime calls. In the callee `add` that is 11 runtime calls
   per invocation. Frame push and pop (`molt_trace_enter_slot` 17.7%, `molt_trace_exit` 17.9%,
   `molt_frame_context_set` 4.1%, `molt_frame_homes` 2.5%) plus locations (`molt_frame_set_col`,
   `molt_trace_set_line`, `molt_frame_set_line_col`, 8.1%) take 51% of the call loop. In `fib` the
   same group takes 48%. CPython pushes a `_PyInterpreterFrame` with a pointer bump and about ten
   stores (`Include/internal/pycore_frame.h:_PyFrame_PushUnchecked`) and creates a frame object only
   when code observes it (`Python/frame.c:_PyFrame_MakeAndSetFrameObject`).
2. **Every name is bound late, through the runtime, by its spelling.** A call to a module function
   reads the global by a string-keyed dictionary lookup on each call (`molt_module_get_global`:
   11.7% of the call loop, 10.6% of `fib`). A method call hashes the method name's bytes on each
   call (`molt_load_method`, 24% of the method loop). An attribute get or set is a runtime call that
   recomputes the object's shape id before it reads its own cache (72% of the attribute loop). A
   constructor resolves `__init__` through the MRO and allocates a bound method on each
   construction (50% of the `struct` loop). `ValueError("x")` resolves `__init__` to a CPython-ABI
   slot wrapper and round-trips through the C-API bridge (62% of the raise loop). CPython
   specializes each such site to a version guard and an index
   (`Python/bytecodes.c:LOAD_GLOBAL_MODULE`, `LOAD_ATTR_INSTANCE_VALUE`, `CALL_PY_EXACT_ARGS`).
3. **Compiled code holds no execution context, so every helper re-enters the runtime.** Safepoint
   polls (`molt_async_work_poll_and_exception_pending`) are runtime calls at every loop backedge and
   call return: 44% of the inline-int loop. Reference counts are out-of-line calls, also on
   immediate ints that need no count: 23% of the same loop. Call admission
   (`molt_function_direct_call_eligible`, `molt_handle_resolve`, `molt_recursion_enter_fast`/
   `exit_fast`) is four calls per direct call. `_tlv_get_addr` is 8.7% self time in the call loop and
   9.6% in `fib`. CPython reads one `eval_breaker` word (`Python/ceval_macros.h:CHECK_EVAL_BREAKER`)
   and passes `tstate` as an argument.

**Plan in brief** (section 5). Seven migrations, each landable alone, each deleting the lane it
replaces:

| stage | migration | closes or moves | target |
|---|---|---|---|
| 1 | Frame records: native-stack frames, plain-store locations, lazy frame objects | HF-185 (frame cost 2, 3, 6), HF-261, part of HF-229 | call loop 3,623 → ≤ 1,900 instr; `fib` 4,346 → ≤ 2,300 |
| 2 | Thread-record state: eval-breaker word, inline recursion depth, inline call admission, inline refcount | HF-185 (stages 4, 5), HF-205, HF-198 (part) | inline-int loop 361 → ≤ 130; call loop → ≤ 1,000 |
| 3 | Compile-time binding: global slots, native signatures, direct calls, context argument, literal table | HF-198 (stage 2), HF-507, HF-79, HF-200 | call loop → ≤ 250; `fib` → ≤ 300 |
| 4 | Inline caches in compiled code (attributes, methods, constructors, module attributes, typed names) and typed-layout deallocation | HF-185 (attr, `struct`), HF-202, HF-206 (part) | attr 1,736 → ≤ 150; method 4,697 → ≤ 350; `struct` 27,001 → ≤ 600 |
| 5 | Exceptions: native exception classes, lazy tracebacks, class-handle matching | HF-561, HF-207, new row (C-API detour) | raise 210,274 → ≤ 1,500 |
| 6 | Unboxed loop carriers and observation-point locals | HF-185 (loop half), HF-229 | inline-int loop → ≤ 8; call loop → ≤ 80; attr → ≤ 40 |
| 7 | TIR inlining of proven small callees with inline frames in the location table | new | call loop → ≤ 12 |

Stages 3 and 4 first bind statically on whole-program facts (section 4.5a). The inline caches in
stage 4 serve only sites where the program contains a possible writer.

A stage's target assumes the stages it depends on have landed. The end state is 10-80 instructions
for a Python call and single-digit instructions for a scalar loop iteration: 45-300x below today on
every row, and 5-70x below CPython. Stages 1, 4 and 5 touch disjoint authorities and can run in
parallel lanes; stages 2 and 3 follow stage 1; stage 7 follows stage 3.

## 1. Method and environment

- Host: macOS 26.4 (Darwin 25.4.0), Apple arm64, 18 cores, load average 11-13 during the runs
  (other lanes were building). Instructions retired and cycles come from `/usr/bin/time -l` and do
  not depend on load. Wall times are medians of 5 runs (3 for the 15 s raise run).
- Molt: a managed development image whose compiler, frontend, backend and runtime equal origin/main
  `fa784d0c77` (`git diff origin/main HEAD -- runtime src/molt/frontend src/molt/cli` is empty). Build: `bin/python -B -m molt.cli build --build-profile
  release` with `MOLT_KEEP_SYMBOLS=1`, Cranelift native backend.
  Binaries are 14.0 MB (23.2 MB with `import struct`).
- CPython: the same image's interpreter, 3.12.15 (clang 22.1.3), run as `python -B -I -S prog.py`.
- Startup subtracted: Molt empty program 192.8M instructions; CPython `-c pass` 88.7M.
- Per-unit instruction counts divide the run's instructions minus startup by the number of units.
  Small-N differential runs (1,000 vs 2,000 iterations) agree for the expensive rows (raise 215K,
  `struct` 26.7K) and are too noisy for cheap rows, so the large-N numbers are authoritative.
- Anatomy: `tools/opt_explorer.py anatomy` (static instructions, branches and call sites per
  function and loop), `objdump` with resolved callees (`disasm_sym.py`), and a sampler
  (`profile_calls.py`) that charges each `sample` call-graph node whose parent is compiled code to
  that runtime entry point (inclusive time of each runtime call that compiled code makes).
- IR: `molt debug ir <source.py> --format json` (the frontend serialization boundary;
  backends lift this wire form into typed SSA before optimization).

Dynamic per-call-site counts with `lldb` were blocked: a launched process did not progress within
120 s (likely a debugger authorization prompt on this host), so runtime calls per unit come from reading the hot
path in the disassembly, confirmed by the sampler's per-callee shares.

## 2. Measured anatomy

### 2.1 One Python call: `total = add(total, i)` (p8)

Source: `def add(a, b): return a + b`, called 10M times from a `for` loop in `main()`.
3,623 instructions per iteration; CPython 866. The loop body without the call (p2) costs 361, so
**the call itself costs about 3,260 instructions in Molt and about 345 in CPython (9.4x).**

The frontend emits this SimpleIR for `add` (20 operations; `ir/p8_call.txt`):

```
trace_enter_slot; check_exception
frame_home_store a -> home[0]; check_exception
frame_home_store b -> home[1]; check_exception
const_none; const 3; frame_context_set(None, 3, None)
line 2
add v56, v57; check_exception
trace_exit; ret
(two cold labels: trace_exit; ret_void)
```

Native code for `add` is 248 instructions with 19 call sites. Its non-raising path executes 137
instructions and makes 11 runtime calls (disassembly with resolved callees). The integer add itself
is inline: tag test, 47-bit sign extension, add, range check, retag, about 15 instructions.

| # | runtime call in `add` (hot path) | what it does | why it is there | cost share of loop |
|---|---|---|---|---|
| 1 | `molt_thread_record` | returns the thread record pointer from TLS | compiled code has no context argument | 1.0% |
| 2 | `molt_trace_enter_slot(code_id)` | enters runtime; takes the invocation namespace; pushes a `FrameEntry` on `FRAME_STACK` (TLS `RefCell<Vec>`), retains code, globals, builtins; pushes `TRACE_FRAME_PUSH_STACK`; sizes and lends homes from the code slot's frame plan | eager frame push | 17.7% |
| 3 | `molt_frame_homes(2)` | enters runtime; checks pending exception; returns the top entry's homes pointer | locals live in runtime homes for introspection | 2.5% |
| 4 | `molt_frame_context_set(None, 3, None)` | enters runtime; decodes argument-zero kind; writes the frame's Python context | zero-argument `super()` support, emitted in every function | 4.1% |
| 5 | `molt_frame_set_col(4, 16)` | TLS `FRAME_STACK` borrow; writes col/end_col of the top entry | caret positions in tracebacks | 3.5% (all four `set_col`) |
| 6 | `molt_trace_set_line(2)` | enters runtime; checks two trace flags; writes the line of the top entry | traceback line | 3.3% |
| 7 | `molt_frame_set_line_col(2, 4, 16)` | writes line and columns again | same | 1.3% |
| 8 | `molt_frame_set_col(11, 16)` | column of the `+` | same | (in 5) |
| 9-10 | `molt_frame_set_col(4, 16)` x2 after the add | as above, twice with equal values | column after the add and again before `trace_exit` | (in 5) |
| 11 | `molt_trace_exit` | enters runtime; pops `TRACE_FRAME_PUSH_STACK`; pops and releases the `FrameEntry` (`FrameEntry::release`, `release_parts`, `frame_bindings_exit`) | eager frame pop | 17.9% |
| - | `frame_home_store` x2 | inline: load old home, store tag and value, `dec_ref` the old value if owned (not taken here) | mirror locals into homes | in compiled self |
| - | 4 `check_exception` | inline: load the pending byte through the record pointer, branch | after operations that the effect oracle treats as may-throw, including the home stores | in compiled self |

The caller loop is 141 static instructions in 18 blocks. Its hot path executes 119 instructions and
13 runtime calls per iteration, plus the direct call of `add` (`molt_call_func_owned` is the cold
fallback; two `molt_dec_ref_obj` sites run only when an old home value is owned):

| runtime call in the caller loop | what it does | why it is there | share |
|---|---|---|---|
| `molt_module_get_global(None, "add")` | enters runtime; reads the active globals from `FRAME_STACK`; checks a trace flag; string-keyed dict lookup in globals, then builtins | the global binding is read by name every call | 11.7% |
| `molt_function_direct_call_eligible(f, 2, shape)` | enters runtime; checks type, arity, binder flag, execution kind | call admission is a runtime query | 3.3% |
| `molt_handle_resolve(f)` | decodes the boxed handle to a pointer | to load the code pointer to compare with the static target | 0.5% |
| `molt_recursion_enter_fast` / `molt_recursion_exit_fast` | TLS depth charge and release | Python recursion limit | 2.7% |
| `molt_async_work_poll_and_exception_pending` x2 | enters runtime; `service_async_work` (signals, pending GC, retirement); reads pending exception | eval-breaker poll at the call return and at the backedge | 8.6% |
| `molt_inc_ref_obj` x3, `molt_dec_ref_obj` x3 | out-of-line; return at once for immediate ints | no type fact elides counts on immediates | 8.9% (with callee) |
| `const_str "add"` | heap literal handle for the global name | name-keyed global read | small (cached) |

Remaining shares: compiled code self time 8.3%, `_tlv_get_addr` is spread across the entries
above (8.7% self). Summed: frame push and pop 43.2%, global lookup 11.7%, polls 8.6%, counts 8.9%,
locations 8.1%, call admission 6.5%, compiled code 8.3%.

**A Python call makes 24 runtime calls (13 in the caller, 11 in the callee); 9 of them take the
full runtime entry** (`RuntimeExecutionGuard::enter`), the rest touch one or more thread-locals.
Compiled code executes 256 of the 3,623 instructions per iteration (119 caller, 137 callee); **93%
of the instructions of a Python call run inside the runtime.** CPython's `CALL_PY_EXACT_ARGS`
performs five `DEOPT_IF` tests, a frame push and argument copies, with no calls
(`Python/bytecodes.c:2761`).

### 2.2 `fib(30)` (p1)

4,346 instructions per call; CPython 520. `fib` compiles to 812 instructions with 89 call sites
(`fib` is not inside a loop, so the backend emits a `molt_frame_set_col` call before every
operation that carries a column: 30 sites). Inclusive shares (1,298 samples of `fib(33)`):
frame push/pop/context/homes 29.9%, location writes 18.2% (`molt_frame_set_col` alone 13.1%),
`molt_module_get_global` for the two recursive reads of `fib` 10.6%, `molt_string_from_bytes` for
the `"fib"` name literal 3.3% (HF-507: the literal is rebuilt per call), counts 6.3%, polls 2.7%,
admission 3.8%, `molt_is_truthy` 2.1%, compiled code 10.2%.

HF-185 recorded `fib` at 0.01x of CPython on 2026-10-14. It is 0.15x now: the landed fixes removed
the run-time name resolution and the 56 binding checks, but not the frame model.

### 2.3 Counted loops (p2, q2b, q2)

`for i in range(N): total += i` in a function: 361 instructions per iteration while `total` fits
47 bits; 2,377 when it does not. CPython 521 in both regimes (it allocates a 2-digit int each
iteration).

The loop body is 104 static instructions with 8 call sites. The SimpleIR per iteration has 20
operations: `frame_home_store` for `i` and for `total`, five `check_exception`, `inplace_add`,
`loop_index_next`. Shares on the inline regime (2,179 samples): the backedge poll 44.0%
(`service_async_work` 13.1% self, `runtime_state_for_gil_in` 7.4%), `molt_dec_ref_obj` and
`molt_inc_ref_obj` on immediate ints 23.2%, compiled code 24.3% (home stores and checks).

In the heap-int regime the add takes the runtime path: `molt_inplace_add` 30.2%, and freeing each
dead int costs `dec_ref_ptr_terminal` 33.7% because a leaf int runs the generic detach cascade
(`DetachedEdgeSink`, `visit_common_payload_owned_values`, `clear_cycle_edges_with_sink`).

### 2.4 Attribute, method, constructor, module function

- **Attribute (q3b, inline regime):** `molt_get_attr_object_ic` 42.3% and `molt_set_attr_object_ic`
  30.3% of the loop. Inside them, the cache check recomputes identity: `object_shape_id` 11.3%,
  `instance_dict_bits_ptr` 8.7%, `class_instance_shape_id` 7.4%, `object_has_class_shape` 7.1%.
  The per-site field cache from ae016af96 exists, but it lives behind a call and its key is
  recomputed by four calls. CPython: `LOAD_ATTR_INSTANCE_VALUE` compares `tp_version_tag` and reads
  `values[index]`.
- **Method (q4):** `molt_call_loaded_method1` 58.6% (frame push/pop again inside),
  `molt_load_method` 23.7%. `molt_load_method` takes the name as `(ptr, len)` bytes, so each call
  hashes and validates the name (`hash_string_bytes`, `from_utf8`) and pins an IC entry.
  Method sites (2026-11-12, section 4.5) replaced both runtime entries on the hit path: p4 runs
  at 352 instructions per call on LLVM against 2,046 before, and a symbolized profile of
  `bench_method_defaults` shows no method load, call dispatch or method cache.
- **Constructor (p5, the perf-gate `struct` row):** `call_type_with_arguments` 51.6%:
  `construct_regular_class` looks up `__init__` through the MRO (`class_namespace_lookup_mro`
  12.3%), allocates a bound method per construction (`molt_bound_method_new` 10.4%), allocates
  the instance with GC admission (`gc_admit_membership` 5.2%, then a registry shard mutex; HF-816
  phase 2 removed the mutex and the hash). Freeing
  the instance costs 31.3% (`dec_ref_ptr_terminal`, field visits through pinned tuples). The
  `__init__` body is 11.7%.
- **`struct.pack` (p6):** `struct.pack` is a compiled Python wrapper (`struct__pack`) around the
  `molt_struct_pack` intrinsic. Per call: `molt_load_method` on the module 22.2% (it walks the
  module class's MRO before the module dict: `class_namespace_lookup_mro`), runtime argument
  binding and frame push for the wrapper (`bind_python_frame` 10.4%, `frame_stack_pop` 6.7%),
  `_normalize_format` 11.0%, the intrinsic 16.2%, of which packing proper is 5.7%.

### 2.4.1 Construction argument storage (HF-685, 2026-11-04)

The later canonical `plain_construction`, `new_and_update` and
`dataclass_construction` programs distinguish a builder cost from the broader
constructor/namespace gap. The cell below compares source `ca1cdefc68c1` with
`540e467c5d`, Linux x86_64, Cranelift, logical release, release compiler and
release-output runtime, Rust 1.99.1 and Valgrind 3.22.0. It counts Callgrind
instruction reads (`Ir`); hardware retired instructions are a separate cell.

Compile each program from `tools/perf_instructions.py` once with
`MOLT_KEEP_SYMBOLS=1`. Capture that same executable with Callgrind at N=0 and
10,000/20,000 actual operations (`new_and_update` receives N=100,000/200,000).
Subtract N=0 function costs and divide by operations; loop/control work stays in
the slope. Every raw exclusive sum matches its event summary. All six K/2K slopes
agree within 0.1%; all 18 outputs and program hashes match exact CPython 3.12.16.
The frontend image is CPython 3.12.15. Function costs follow the
[Callgrind format](https://valgrind.org/docs/manual/cl-format.html);
inclusive rows overlap and cannot be summed as a semantic partition.

| Primitive | Base Ir/op | Head Ir/op | Change |
| --- | ---: | ---: | ---: |
| `plain_construction` | 16012.50910 | 12123.85650 | -24.285% |
| `new_and_update` | 27740.20570 | 27875.10090 | +0.486% |
| `dataclass_construction` | 29268.72200 | 29247.29260 | -0.073% |

Plain construction executes 17 pointer hashes per operation. Its builder map is
checked twice per push, then an independent storage set is checked again; both
registries are updated on allocation and retirement. Hash bodies plus the three
provenance helper bodies account for 3,435.96 Ir/op (21.46%), before Box and lock
overhead. This is a measured removable subset, not a complete mechanism partition.

The managed builder now contains its typed `CallArgs` value inline. It has one
storage owner, with Rust size/alignment and the `inline_rust`,
`linear_unpublished` heap-kind contract. The external Box, pointer payload,
builder map, storage set and runtime-state mutex are retired together. A live
compiler-owned builder supplies the unsafe projection's lifetime; a live
wrong-kind object is rejected before projection. This retains the existing ABI
precondition rather than admitting forged/freed addresses. Native, LLVM and WASM
pass opaque handles and contain no payload offset. Shared builders retain copies;
unique builders transfer argument edges. Cleanup empties both fields before any
edge release, leaving valid empty inline storage through deallocation. Allocation
refusal releases prepared keyword/vector storage; inline bytes belong to normal
object accounting. The owning call-custody contract is
[SIMPLE_IR_JSON_SCHEMA.md](../../spec/areas/compiler/SIMPLE_IR_JSON_SCHEMA.md).

The corrected mechanism removes every builder-registry hash caller. Plain's
remaining usize-hash slope is 0.0003 calls/op; its mimalloc allocation entry falls
from 4.0000 to 3.0003 calls/op, and free from 4.0005 to 3.0007, matching the removed
external Box. The other primitives have zero steady-state builder calls:
new-and-update's four pointer hashes belong to attribute IC lookup, while the
dataclass's nine belong to retirement and callable-target lookup. Their larger
resolution/retirement obligations remain; these measurements do not close HF-685,
HF-680/HF-688, HF-205 or HF-79/HF-226.

Two sequential read-only design and implementation-readiness reviews accepted
this mechanism after an explicit producer/consumer lifetime audit, initialization
and reentry rules, and a fixed performance criterion. The affected differentials
pass against CPython 3.12 on native, LLVM and WASM, covering constructor/new/init
variants, namespace identity/update, slots, vars, pickling, argument
failure/expansion and reentrant release. The runtime semantic gate also passes.
Serial failed-cell retries retain the guards: the initial concurrent LLVM build
reported unequal bytes for identical object inputs, and two WASM builds exceeded
their 600-second guard. Those build incidents do not become semantic passes;
the matching serial receipts establish the affected semantic cells.
The five-pair native hardware A/B uses exact CPython 3.12.16 and the unchanged
per-primitive noise bounds. Plain qualification requires every head slope below
every base slope; material regression on either other primitive is an increase
beyond its existing bound. Allocation/RSS and artifact size remain separate claims.

A single five-pair hardware run on macOS aarch64 compares the same programs and
profiles at base `ca1cdefc68c1` and head `4c8b6bd2e5` (production sources equal to
`540e467c5d`), with exact CPython 3.12.16. Counts below are median N=K minus N=0
`/usr/bin/time -l` retired-instruction slopes; K is 100,000 actual operations.
The paired ratio median need not equal the ratio of the two medians.

| Primitive | Base retired/op | Head retired/op | Paired head/base median | Paired spread | Qualification |
| --- | ---: | ---: | ---: | ---: | --- |
| `plain_construction` | 16670.41749 | 12110.77932 | 0.726705 | 0.169% | separated; within existing spread bound |
| `new_and_update` | 27460.99875 | 27519.57211 | 1.001775 | 29.721% | inconclusive; head/CPython spread exceeds 1.5% bound |
| `dataclass_construction` | 28975.14136 | 28938.18734 | 0.999063 | 0.093% | within existing spread bound; effectively unchanged |

Plain's per-runtime Molt/CPython spreads are 1.180%/1.405%, below its 4.2%
bound, and every head slope is below every base slope. Dataclass's corresponding
spreads are 0.291%/0.291%, below 1.4%. New-and-update retains the head outlier of
35,685.84246 retired/op and its 29.305% head/CPython spread; no sample is discarded
or repeated, and no family-wide no-regression claim follows. Median peak RSS
falls 0.42%, 0.83% and 0.15% for plain, new-and-update and dataclass respectively;
binary size grows 1.58%, 1.50% and 1.41%. These cells establish the scoped plain
construction improvement, not closure of the broader construction gap.

The tables retain the top 15 exclusive functions of **each** build as one union.
Ranks identify membership; `-` means outside that build's top 15. Costs retain
signed startup differencing, including zero for retired functions. Names abbreviate
`molt_runtime::` as `rt::`. Full call edges and review/proof receipts stay in the
private canonical lane artifacts. No sampled percentage is converted to Ir.

#### `plain_construction`

| Rank B/H | Function | Base exclusive/inclusive Ir/op | Head exclusive/inclusive Ir/op | Calls B/H | Mechanism |
| --- | --- | ---: | ---: | ---: | --- |
| 1/- | `<std::hash::random::RandomState as core::hash::BuildHasher>::hash_one::<&usize>` | 1462.03/2397.04 | 0.03/0.04 | 17.000/0.000 | hashing |
| 2/- | `<core::hash::sip::Hasher<core::hash::sip::Sip13Rounds> as core::hash::Hasher>::write` | 934.93/934.88 | 0.17/0.29 | 16.999/0.004 | hashing |
| 3/1 | `rt::object::dec_ref_ptr_terminal_body` | 439.03/5171.85 | 433.03/4201.62 | 2.000/2.000 | refcount/retirement |
| 4/- | `rt::call::bind::arguments::callargs_builder_is_live` | 380.00/1085.00 | 0.00/0.00 | 5.000/0.000 | builder guards/binding |
| 5/- | `rt::call::bind::arguments::callargs_ptr` | 380.00/1110.00 | 0.00/0.00 | 5.000/0.000 | builder guards/binding |
| 6/2 | `rt::object::seq_access::pin_tuple` | 356.04/356.04 | 356.04/356.04 | 4.000/4.000 | metadata guards |
| 7/3 | `rt::object::object_shape_id` | 344.00/504.00 | 344.00/504.00 | 18.000/18.000 | type/shape guards |
| 8/4 | `molt_dec_ref_obj` | 311.00/3621.02 | 311.00/3614.46 | 7.000/7.000 | refcount/retirement |
| 9/- | `rt::call::bind::arguments::require_callargs_ptr` | 279.00/2019.00 | 0.00/0.00 | 3.000/0.000 | builder guards/binding |
| 10/5 | `rt::object::alloc_object_zeroed_with_aux_policy` | 275.04/708.06 | 287.04/887.01 | 2.000/2.000 | allocation |
| 11/7 | `core::ptr::drop_glue::<rt::object::seq_access::PinnedTuple>` | 268.03/268.03 | 268.03/268.03 | 4.000/4.000 | refcount/retirement |
| 12/8 | `rt::object::heap_lifecycle::take_best_buffer::<u64>` | 264.04/264.04 | 264.04/264.04 | 4.001/4.001 | allocation/retirement |
| 13/9 | `rt::call::bind::inline_cache::try_call_bind_ic_fast` | 263.97/4843.14 | 262.97/4936.90 | 1.000/1.000 | call binding |
| 14/6 | `rt::builtins::frames::namespace::take_invocation_namespace` | 262.00/292.00 | 280.00/310.00 | 1.000/1.000 | call/frame binding |
| 15/10 | `molt_frame_set_col` | 238.00/238.00 | 238.00/238.00 | 7.000/7.000 | call/frame binding |
| -/11 | `<rt::builtins::frames::FrameEntry>::release` | 235.00/268.00 | 235.00/268.00 | 1.000/1.000 | call/frame binding |
| -/12 | `rt::object::builders::canonical_special_singleton_bits` | 224.01/224.01 | 224.01/224.01 | 7.000/7.000 | runtime entry/singletons |
| -/13 | `rt::object::instance_dict_bits_ptr` | 164.00/404.00 | 216.00/396.00 | 4.000/4.000 | dictionary admission |
| -/14 | `molt_callargs_push_pos` | 209.00/2125.04 | 191.00/325.51 | 2.000/2.000 | builder guards/binding |
| -/15 | `rt::object::accessors::guard_layout_match` | 186.00/276.00 | 186.00/276.00 | 2.000/2.000 | type/shape guards |

#### `new_and_update`

| Rank B/H | Function | Base exclusive/inclusive Ir/op | Head exclusive/inclusive Ir/op | Calls B/H | Mechanism |
| --- | --- | ---: | ---: | ---: | --- |
| 1/1 | `rt::builtins::attributes::get_attr_object_ic_with_mode` | 887.99/14060.55 | 887.99/14296.61 | 4.000/4.000 | attribute guards |
| 2/2 | `rt::builtins::attr::cached_class_namespace_mro` | 780.28/1435.81 | 780.26/1435.09 | 10.000/10.000 | attribute guards |
| 3/3 | `<rt::builtins::attr::class_cache::ClassLookupCache>::lookup` | 780.13/780.13 | 780.15/780.15 | 12.003/12.003 | attribute guards |
| 4/4 | `rt::builtins::attr::bind_descriptor` | 757.00/3621.81 | 755.00/3795.60 | 2.000/2.000 | descriptor binding |
| 5/5 | `rt::builtins::type_ops::type_of_bits` | 657.00/1500.00 | 657.00/1500.00 | 12.000/12.000 | type/shape guards |
| 6/6 | `rt::builtins::attributes::class_lookup::attribute_lookup_transaction::<rt::builtins::attributes::attr_lookup_ptr_with_mode::{closure#0}>::{closure#0}` | 642.00/6189.32 | 642.00/6328.69 | 2.000/2.000 | attribute guards |
| 7/7 | `rt::builtins::attr::object_attr_lookup_inner` | 581.00/7085.50 | 581.00/7217.84 | 3.000/3.000 | attribute guards |
| 8/8 | `molt_dec_ref_obj` | 538.99/4507.30 | 538.99/4498.52 | 12.000/12.000 | refcount/retirement |
| 9/9 | `rt::builtins::classes::builtin_classes` | 525.13/524.58 | 525.12/525.10 | 21.005/21.005 | runtime entry/singletons |
| 10/- | `rt::builtins::attributes::class_lookup::type_attr_lookup_ptr_inner` | 452.04/2199.52 | 201.00/2303.48 | 1.000/1.000 | attribute guards |
| 11/10 | `rt::call::bind::inline_cache::load_method` | 430.00/7033.51 | 408.00/7108.19 | 2.000/2.000 | call binding |
| 12/12 | `rt::object::object_shape_id` | 396.00/616.00 | 396.00/616.00 | 22.000/22.000 | type/shape guards |
| 13/13 | `rt::object::builders::canonical_special_singleton_bits` | 384.00/384.00 | 384.00/384.00 | 12.000/12.000 | runtime entry/singletons |
| 14/14 | `rt::builtins::attr::object_attr_lookup_inner::{closure#0}` | 368.00/4694.76 | 361.00/4827.10 | 3.000/3.000 | attribute guards |
| 15/15 | `<std::hash::random::RandomState as core::hash::BuildHasher>::hash_one::<&usize>` | 344.30/564.49 | 344.30/564.49 | 4.002/4.002 | hashing |
| -/11 | `rt::object::instance_dict_bits_ptr` | 313.12/746.12 | 404.12/732.12 | 8.005/8.005 | dictionary admission |

#### `dataclass_construction`

| Rank B/H | Function | Base exclusive/inclusive Ir/op | Head exclusive/inclusive Ir/op | Calls B/H | Mechanism |
| --- | --- | ---: | ---: | ---: | --- |
| 1/1 | `rt::builtins::attr::bind_descriptor` | 857.00/3562.94 | 866.00/3576.62 | 2.000/2.000 | descriptor binding |
| 2/2 | `<std::hash::random::RandomState as core::hash::BuildHasher>::hash_one::<&usize>` | 766.09/1229.14 | 766.06/1229.10 | 9.000/9.001 | hashing |
| 3/3 | `rt::object::dec_ref_ptr_terminal_body` | 761.98/8914.29 | 755.98/8905.47 | 3.000/3.000 | refcount/retirement |
| 4/4 | `rt::object::alloc_object_zeroed_with_aux_policy` | 554.01/1963.63 | 554.01/1951.39 | 4.000/4.000 | allocation |
| 5/5 | `<rt::object::heap_lifecycle::DetachedEdgeSink>::release_all` | 553.00/2522.95 | 553.00/2522.95 | 3.000/3.000 | allocation/retirement |
| 6/7 | `rt::object::heap_lifecycle::take_best_buffer::<u64>` | 521.01/521.01 | 521.01/521.01 | 8.000/8.000 | allocation/retirement |
| 7/8 | `rt::object::gc::gc_untrack` | 514.71/642.35 | 515.61/643.12 | 4.000/4.000 | GC tracking |
| 8/9 | `rt::builtins::attr::cached_class_namespace_mro` | 468.17/860.92 | 466.39/831.31 | 6.000/6.001 | attribute guards |
| 9/10 | `molt_dec_ref_obj` | 459.00/5344.99 | 459.00/5340.38 | 9.000/9.000 | refcount/retirement |
| 10/11 | `molt_lang_obj_model::release_ptr` | 448.01/1793.49 | 448.01/1796.18 | 4.000/4.000 | refcount/retirement |
| 11/12 | `rt::object::seq_access::pin_tuple` | 445.24/445.24 | 442.80/442.80 | 5.003/4.975 | metadata guards |
| 12/13 | `rt::object::gc::gc_admit_membership` | 437.27/534.31 | 436.48/533.76 | 3.000/3.000 | GC tracking |
| 13/14 | `rt::object::object_shape_id` | 432.00/672.00 | 432.00/672.00 | 24.000/24.000 | type/shape guards |
| 14/6 | `rt::object::instance_dict_bits_ptr` | 410.00/1010.00 | 540.00/990.00 | 10.000/10.000 | dictionary admission |
| 15/15 | `<std::hash::random::DefaultHasher as core::hash::Hasher>::write` | 408.04/408.04 | 408.01/408.01 | 8.001/8.000 | hashing |

### 2.5 Raise and catch (p7, HF-561)

This is the historical constructor-detour measurement. See the
[2026-11-05 refresh](#hf-561-refresh-and-first-implementation-slice-2026-11-05)
for the current mechanism and measured first slice.

210,274 instructions per iteration; CPython 2,038 (103x; wall 15.46 s against 0.09 s). Shares
(12,372 samples):

- **Constructing `ValueError("x")`: 62.6%.** `construct_exception_from_args` finds `__init__` with
  `class_attr_lookup`, which returns a CPython-ABI descriptor. `bind_descriptor` calls
  `molt_cpython_abi::api::descriptor::get`, and the call goes through
  `call_foreign_with_arguments` → `slot_wrappers::method_call` → `raw_call`. The bridge publishes
  a `PyObject` view of the new exception (`publish_cold_pyobj` 20.8%), refreshes and commits its
  exception view (`refresh_exception_view` 20.7%, `commit_exception_view` 9.0%), and keeps handle
  tables in SipHash `HashMap`s behind `parking_lot` mutexes (SipHash 10%+, mutex lock and unlock 3.2% self).
  A probe (`x1`, section 9) shows the same detour at the language level: Molt
  prints `<object object at ...>` for `type(ValueError.__init__)` and for
  `type(ValueError("x").__init__)`; CPython prints `wrapper_descriptor` and `method-wrapper`. This
  is a correctness defect as well as the cost.
- **Raising: 16.7%** (`molt_raise` → `record_exception_with_caller_frame` 16.1%, which builds the
  traceback object eagerly: `exception_materialize_traceback_bits` 6.5%).
- **Freeing the exception: 11.8%** (`molt_dec_ref_obj` → terminal detach, view release).
- Handler match, context set, clear, push, pop: about 3%.

CPython's raise costs one exception allocation, one traceback entry and one frame object per
frame activation (`Python/ceval.c:924-941`, `PyTraceBack_Here(_PyFrame_GetFrameObject(frame))`),
and the handler comes from the code object's exception table (`Python/ceval.c:get_exception_handler`).

## 3. Root causes, stated as missing invariants

1. **No frame invariant.** Nothing states when a frame must exist. The backend emits a frame push,
   homes, argument-zero context and per-operation locations for every function, and the runtime
   implements them as heap-backed thread-local vectors. CPython's invariant: an interpreter frame
   is a fixed-size record on a per-thread stack; a frame object exists only after an observer asks
   for one, and `take_ownership` copies the record out when the object outlives it
   (`Python/frame.c`).
2. **No binding invariant at use sites.** The frontend proves stable module functions
   (`frontend/lowering/sema_state.py:_module_stable_funcs`) and emits `call_guarded`, but the site
   still reads the global by name and asks the runtime for admission. Attribute, method and
   constructor sites carry names as bytes and keep their caches in the runtime. No typed fact says
   "this site reads module slot k" or "this site reads field j of class C".
3. **No context invariant.** Compiled code never owns the execution context. Each helper rebuilds
   it, and per-thread state that is a single word (eval breaker, recursion depth, pending
   exception, current location) is reached through calls. The thread record from frame-cost
   stage 1 (`THREAD_RECORD_EXCEPTION_PENDING_OFFSET`, `THREAD_RECORD_PENDING_INVOCATION_OFFSET` in
   `molt-codegen-abi/src/lib.rs:165-168`) is the correct seed: it has two fields.

Two contributing causes follow from these: the effect oracle treats frame-home stores as may-throw,
which keeps `check_exception` after each one (HF-185), and immediate values carry no type fact that
elides reference counts.

## 4. Target architecture

### 4.1 Execution context

Every compiled function takes `ctx: *mut ThreadRecord` as its first native argument, as CPython
passes `tstate` (`Include/internal/pycore_pystate.h:_PyThreadState_GET` reads `_Py_tss_tstate`
once; internal functions take `tstate`) and Wasmtime passes `VMContext`. Entry trampolines (the
`*_molt_trampoline_N` symbols and the C-API entry points) read TLS once and pass `ctx`. Runtime
slow paths take `ctx` and never read TLS.

`ThreadRecord` layout is generated in `molt-codegen-abi` (one authority, consumed by every
backend):

| field | type | written by | read by |
|---|---|---|---|
| `pending_exception` | u8 (exists) | runtime raise paths | inline checks |
| `eval_breaker` | u32, atomic relaxed | signal handler, GC scheduler, async queue, stop-the-world requests | polls |
| `py_recursion_remaining` | i32 | inline call prologue | inline check, `sys.setrecursionlimit` |
| `frame_top` | `*mut FrameRecord` | inline push/pop | tracebacks, `sys._getframe`, frame objects |
| `pending_invocation` | u64 (exists) | direct-call handoff | callee entry (removed in stage 3) |
| `runtime_generation` | u64 | runtime init/shutdown | cache validity (HF-200) |
| `owner_thread_id` | u64 | thread attach | biased refcount (free threading) |

**Invariant J1.** On the non-raising path, compiled code reaches per-thread execution state only
by loads and stores at generated offsets from `ctx`. Check: a codegen census test lists the runtime
symbols each backend may import on a fast path; `molt_thread_record`,
`molt_async_work_poll_and_exception_pending`, `molt_recursion_enter_fast`/`exit_fast`,
`molt_frame_set_col`, `molt_frame_set_line_col`, `molt_trace_set_line`, `molt_trace_enter_slot`,
`molt_trace_exit`, `molt_frame_homes`, `molt_frame_context_set` and
`molt_function_direct_call_eligible` are not in any list. The type form: runtime fast-path helpers
take `&ExecCtx<'t>`, a token that only the attach transition creates, so a helper cannot be called
without a context in scope.

### 4.2 Calling convention

Each compiled function has two entries (mypyc's `CPyDef_f` native function and `CPyPy_f` wrapper;
Cython's `cdef`/`cpdef`; CPython's PEP 590 vectorcall, `Objects/call.c:_PyFunction_Vectorcall`):

- **Native entry** `f$n(ctx, a0..an) -> Value` with exact positional arity, closure environment as
  an explicit parameter, and a declared result carrier. Its signature is a typed fact,
  `NativeSignature { arity, closure, params: [Carrier], result: Carrier, may_raise, frame: FramePlan }`,
  produced once per function by the frontend/TIR and consumed by every backend.
- **Generic entry** `f$g(ctx, callable, args*, nargs, kwnames) -> Value` binds defaults, keywords,
  `*args` and `**kwargs` per the call-binding contract, then calls `f$n`. Python callers, the
  runtime, and unproven sites use it.

Each call site carries a typed binding class, decided by the frontend from binding-flow facts:

| class | when | lowering | cost |
|---|---|---|---|
| `Proven(FunctionId)` | the verified namespace premise proves the slot holds this function at the site (`docs/design/verified_namespace_premises.md`: only the owning module writes it, verified over the closure) | `call f$n(ctx, args)` | call + moves |
| `Guarded(FunctionId, GlobalSlot)` | stable by the frontend's premise, not proven over the whole closure | load slot; compare with the function object's address; equal: `call f$n`; else `call f$g` | 1 load, 1 compare, 1 branch |
| `Monomorphic(SiteId)` | unknown callee | inline compare of the callee with the site record's cached function; hit: `call` cached native entry; miss: `f$g` path that refills the site record | 2 loads, 1 compare |
| `Dynamic` | anything else | generic call | runtime |

The callee prologue does the recursion check as CPython does (`Python/ceval.c:_Py_EnterRecursivePy`:
`py_recursion_remaining-- <= 0`): one decrement and one branch in `ctx`, cold path
`molt_raise_recursion_error(ctx)`. A native stack-pointer check against a limit in `ctx` guards the
host stack on native (CPython 3.14 stack protection; HotSpot guard zones); WASM uses Wasmtime's
`max_wasm_stack` trap plus the depth count.

Status and plan (2026-11-15). Step 1 landed in this slice's branch: the depth word and a pointer to
the runtime's one limit live in the thread record (`THREAD_RECORD_RECURSION_DEPTH_OFFSET`,
`THREAD_RECORD_RECURSION_LIMIT_PTR_OFFSET`, published with the execution binding), and every
compiled call site charges them inline from one generator (`thread_record::generate_recursion_*`);
`molt_recursion_enter_fast`/`exit_fast` are deleted. The depth stays a count against a pointer, not
CPython's per-thread `py_recursion_remaining`, because `sys.setrecursionlimit` would then have to
rewrite every thread's record and Molt has no per-runtime thread registry. Next, in order:
(2) the machine-stack guard: a soft/hard stack-limit word set at thread attach from the OS bounds
(`pthread_get_stackaddr_np`, `pthread_getattr_np`, `GetCurrentThreadStackLimits`), checked in the
prologue with one compare (Go's `stackguard0`, Cranelift/Wasmtime `stack_limit`, GraalVM's
prologue check, CPython 3.14's soft and hard limits: `RecursionError` between them, fatal below
the hard one). The guest stack grows by reservation, not by switching
(2026-11-15, molt-runtime `state/program_stack.rs`): every thread that runs compiled code runs on
1 GiB of reserved address space (`runtime/native_launch_abi.toml` `[program_stack]`), committed
only as the stack reaches it. The Linux and BSD main thread switches to it once at the entry
(`molt_run_program_entry`, one mapping entered with `psm::on_stack`, staying the OS main thread;
runtime init maps it before the Linux `RLIMIT_DATA` memory backstop, which charges a writable mapping
in full when it is made, and threads under that backstop request the C library's stack); Windows reserves it in the
PE header (`/STACK`, `--stack`), because a switched stack there is a fiber whose size is committed;
the macOS main thread runs on its own stack, sized in the Mach-O header (`-stack_size`, 512 MiB, which
ld allows at most on arm64, about three million frames), because on a switched stack `sample` and
Instruments cannot walk the frames and attribute every sample to `_dyld_start` (2026-11-18);
runtime-started threads request it unless `threading.stack_size()` was set. That has no hot split,
no per-call switch and no fast-path cost. Measured: before, native Molt died with SIGSEGV between
10,000 and 50,000 frames; now `down(1_000_000)` returns as on CPython 3.14 (0.39 s, 252 MB peak RSS),
and `native_stack_exhaustion.py` reaches `RecursionError` at its raised limit. The prologue guard
still turns an exhausted reservation into `RecursionError` instead of SIGSEGV;
(3) the depth charge moves from call sites into the same prologue and the call-site
charges are deleted; (4) WASM through LLVM links with `wasm-ld --stack-first` so the shadow stack
traps on overflow, and the host sizes the engine stack (Wasmtime `max_wasm_stack`, a Node worker's
`resourceLimits.stackSizeMb`) from a required-stack figure the compiler emits; a trap stays fatal
and is reported as stack exhaustion. Measured defect behind (4): on the old WASM code generator
`method_site_guard_mutations.py`'s `deep.down(100000)` exhausts V8's stack before the limit of 1000
and the host's later scope exit aborts on custody. Later: the same growth on WASM, the
cold path resuming the call on a fresh stack-switching continuation (Phase 3; Wasmtime and
SpiderMonkey; V8 ships only JSPI), which replaces the host-sized engine stack.

**Argument binding (HF-670, 2026-11-29).** The compiled entry is the native convention for
compiled-to-compiled calls; what kept calls off it was argument binding. A proven call needed an
exact positional call of a callee with no keyword-only, `*args` or `**kwargs` parameter, and any
keyword call went through a heap `CallArgs` builder that matched keyword strings at run time
(7,134 instructions per iteration on LLVM for `two_args(i, memo=None)` against CPython's 986).
Now each `def`'s `PythonSignature` rides on its `func_new`, a call with named keywords (no `*` or
`**`) of a name the frontend knows as a function crosses the wire as one `call_keywords`
(operands in source order plus `KeywordNames`), and the
whole-program and object-constituent pipelines both pass proven calls through the compile-time
binder (`molt_ir::call_binding::bind_static_call`, in `passes/call_binding.rs`) before
terminal lifetime placement. A constituent reads the signature carried with the published target
and the external declaration's physical arity. Binding produces the
ordinary proven positional call: operands permuted into entry order, so evaluation order is
unchanged and no name is compared at run time. A call it cannot bind keeps its keyword form and
takes `molt_call_vector_owned(callable, words, npos, nkw)`, whose spilled words are the adopted
values then the keyword-name literals: no builder, no tuple. The refusal is a build diagnostic
(`MOLT_INLINE_STATS=1`, `tir/call_binding.txt`), never an error. Keyword calls that omit a keyword-only default
use the vector binder, which reads the mutable `__kwdefaults__` at call time. Keyword calls of other callees keep the builder until
slice 4 moves them to the vector entry. Slices 2-6 (positional defaults through
`function_default`, fixed-shape `*t`/`**d`, keyword calls of unknown callees, unknown-shape stars,
unknown-callee inline admission) are in `docs/agent/V1_HANDOFF_FINDINGS.md`, HF-670.

**Shared stdlib qualification (HF-847, HF-670, 2026-12-01).** In the vendored FASTA workload,
`bisect.bisect_right` calls `_bisect.bisect_right` across modules with four positional arguments
and an explicit `key`. The initializer proof supplies the target and its Python signature before
partitioning. An object constituent binds the arguments before terminal drops and emits a direct
branch to the declared entry. Its recursion, exception, frame and argument ownership behavior
follow the existing proven positional call. Each supplied argument's custody must match the
physical entry, excluding its captured callable and any lexical closure transport.

At `n=100000` on macOS arm64, both release backends removed 800,000 vector helper entries.
The original and candidate printed all 1,016,745 bytes emitted by CPython 3.12.16. Following one
warmup, eight alternating pairs produced these medians on the complete executable.

| Backend | Retired instructions, before → after | Wall ms, before → after | Machine-code section bytes, before → after |
| --- | ---: | ---: | ---: |
| LLVM | 12,450,488,972 → 9,360,480,703 | 422.49 → 321.72 | 7,070,584 → 7,070,392 |
| Cranelift | 12,774,043,919 → 9,593,753,673 | 432.16 → 324.54 | 7,963,000 → 7,966,968 |

At this first-slice revision, each binary resumed the globally retained generator 800,000 times
and executed 800,000 bisections. The outer call through the local `bb` still used the generic
entry for its omitted positional and keyword-only defaults. Three LLVM product builds with prebuilt tools and a fresh compiler
cache per sample took median 5.65 s before and 6.01 s after within the compiler. The backend
subprocess took median 1.90 s and 1.92 s. Guarded process-tree peak RSS medians were 914.0 MB
and 967.9 MB. A shared-cache provider-edit witness checked both qualified and from-import calls
through a stable definition, decoration and rebinding, mutation of `__code__` and
`__kwdefaults__`, and restoration of the original source. Each generation matched CPython on
large integers, subclass overrides, binding errors, exception flow and finalizer ordering.

**Captured functions and live defaults (HF-847, HF-670, 2026-12-01).** In the complete
document Rust links an init-dominated static cell read to the unique synchronous, closure-free
`func_new` stored there. A call whose callee is the closure-free `func_new` value itself binds the same way: SSA
identity is the proof. Its definition must dominate that store on normal and exceptional
paths, and no parameter, mutable variable write or second store may provide another value.
The read carries the function table identity and the definition's `PythonSignature`. Object
partitioning projects that identity to a local body or an external declaration. Static cell
eligibility already excludes observable namespace and code rebinding.

A source-order keyword call in a module body can instead capture the result of its own
`func_new`. The compiler admits that producer when the successful allocation continuation
dominates the call, its operand has no alternate definition, and the namespace premise
rules out code rebinding. This permits the existing TIR binder to reorder the evaluated
arguments into entry order without requiring an InitOnce module cell. A store to the
module binding does not replace an already captured function object.

Before lifetime placement, the binder follows the existing SSA value-forwarding relation from
the captured callable, including frame-home stores. It checks the physical entry and supplied
argument custody and binds fixed positional and keyword-only parameters in entry order.
After all supplied arguments are evaluated, it reads omitted positional arguments from the
current defaults tuple, relative to its end. It looks up each omitted keyword-only argument
by its code-object name in the current keyword defaults. In-place dictionary changes need no
function version change.

Each probe retains its result, so its ABI permits a refcount write. A missing default, a rich
key that might invoke Python, a keyword dictionary subclass, or a default equal to the
callable sends the original arguments to the ordinary binder. Free-threaded execution takes
that path for omitted defaults. The ordinary binder keeps its dictionary alive through a
reentrant equality callback and reads the current dictionary again for each later parameter.
Fast and fallback calls keep the same source location, exception handler and result custody.

The vendored FASTA captures `bb = bisect.bisect`, then calls it with `lo`, `hi` and `key`
omitted. At size 100,000 both native backends emitted direct calls to the published
`bisect_right` and matched 1,016,745 CPython 3.12.16 bytes. Against public `dffacf93e668`,
eight alternating pairs after warmup gave these complete-process medians.

| Backend | Retired instructions, before → after | Wall ms, before → after | Machine-code section bytes, before → after |
| --- | ---: | ---: | ---: |
| LLVM | 9,270,473,806 → 6,557,663,386 | 365.26 → 265.69 | 7,067,832 → 7,045,432 |
| Cranelift | 9,527,568,414 → 6,824,713,348 | 382.24 → 276.48 | 7,964,728 → 7,943,928 |

Each product reduced general positional call entries from 1,600,013 to 800,013. Each added
1,600,000 positional and 800,000 keyword-default probes, increasing total counted runtime
entries from 5,070,200 to 6,670,200. Both still resume the globally retained generator and
run the bisection 800,000 times. Four fresh application-cache builds per backend with prebuilt
tools took median LLVM 7.83 s → 7.92 s and Cranelift 4.07 s → 4.33 s. Backend subprocess medians were
2.41 s → 2.47 s and 0.55 s → 0.59 s, and guarded peak process-tree RSS medians were
1102 MB → 1086 MB and 701 MB → 704 MB, respectively. Provider-only edits, rebindings, changed signatures
and restoration through one application cache tested both native backends.

LLVM's linked Wasm also matched the byte oracle. Linked size was 8,376,673 → 8,381,605 bytes. Eight paired Node 26.13.0 executions, including startup and JIT, took median 1015.62 → 761.44 ms. The relocatable application contains three direct call relocations to the external `bisect_right` entry after live default checks.

In a lexical inventory of 690 CPython 3.12.16 standard-library files, 605 calls use a local
attribute capture. Sixteen spell an imported module, and two match a fixed Python source
definition with the observed positional shape. Both supply every parameter. The ten bundled
CLBG programs have nine such capture sites, including the two FASTA sites with omitted defaults.
On the sealed SQLGlot application input, 272 observed cross-file calls to matching-name,
undecorated fixed Python functions omitted defaults, including 117 that omitted at least two.
The corresponding HTML5 plain-function cohort had zero. The ordinary method cohorts had 2,302
and 9,495 such events, respectively. Receiver and descriptor identity, inter-module catalog
publication and shared resolution of several defaults remain open.

**Bisection callable identity and bounds (2026-12-02).** The public module
reexports the private callables, matching CPython's identity and eliminating
the additional compiled wrapper. The runtime resolves length only at the
omitted or `-1` upper bound. It preserves the target version's conversion and
key-callback order, uses native-width indices and the shared truth-valued
comparison. Release Cranelift differential output on Darwin arm64 matched
exact CPython 3.12.16 and 3.15.2. Five alternating pairs on the 3.15 C-bar
workload at `fd8e3aa670` and the candidate measured 9,742.6 → 9,490.5 retired
instructions per iteration and 12,945,600 → 12,909,664 executable bytes.
Both matched the oracle at 0 and 200,000 iterations. The historical C
reference is 87.9 instructions per iteration. In this first candidate,
the initializer's captured function reaches TIR as an ordinary function
object and the call uses runtime binding.

**Canonical from-import publications (HF-670, 2026-12-02).** The existing
initializer proof follows a completed canonical from-import through admitted
reexport cells. The frontend gives the consuming cell read the canonical
function declaration and signature. The Rust function table resolves its
identity before partitioning. Ordinary positional and guarded calls use the
captured-function binder when callable and argument custody agree with the
declaration. Guard mismatches and unproven cells use ordinary binding.
Callbacks in supplied arguments run before the live-default probes.

On Darwin arm64 release Cranelift targeting Python 3.15, five alternating
pairs of the bisect C-bar program measured 9,744.7 to 6,702.6 retired
instructions per iteration. Executable size grew from 12,944,784 to
12,961,600 bytes. Both variants used the same Rust consumer at
`ebfb16924d`, and both matched exact CPython 3.15.2 at 0 and 200,000
iterations. The control used the original frontend publication transport.
The candidate's sampled generic `molt_call_func_owned` stacks all belonged
to module initialization. The native default differential observed an
argument callback that changed defaults, multiple changes during argument
evaluation, and a rebound callable.

The stacked candidate deletes the private module's helper through its
lexical binding. The closed namespace proof can then admit the private
module and resolve the reexport directly to `py._bisect.bisect_left`.
Three additional alternating pairs measured 6,686.2 to 6,459.9 retired
instructions per iteration and 12,961,600 to 12,909,792 executable bytes.
Both variants matched the oracle. HF-670 remains open.

**Invariant J2 (call refinement).** For every site, when its guard holds, the native call and the
generic call produce the same observable result, exceptions and reference effects. Check: a test
build mode forces every guard to miss; the differential corpus must produce identical output in
both modes (the "reference meaning" rule of HF-485). `Proven` sites carry the premise's proof
identity; the premise checker refuses the build when a write to the slot appears.

### 4.3 Frame records and lazy frame objects

Settled 2026-11-10 and landed in two steps: records live in the per-thread frame arena, not in
the native stack frame (stable addresses, the same on every backend). The record chain headed by
`ThreadRecord.frame_top` is the runtime's one frame authority
(`molt-runtime/src/builtins/frames/records.rs`). A record is six header words (`prev`, `function`,
`code`, `flags`, `observer`, `location`; `molt-codegen-abi` `FRAME_RECORD_*`) followed by the
frame's homes; its base is the homes base compiled code already addressed.

- A **synchronous function** pushes and pops its record inline. One generator per transition
  (`molt-codegen-abi/src/frame_record.rs`: `generate_frame_push`, `generate_frame_pop`) serves
  Cranelift (inline), LLVM (an always-inlined body per frame shape) and WASM (one push body and
  one pop body per module). The push takes the handed function from
  `ThreadRecord.pending_invocation` when its code owns this slot and the arena chunk has room
  (`arena_top`, `arena_limit`); the record retains its function and code, as CPython 3.12 holds
  `f_funcobj` and `f_code` strong, and reads globals and builtins from the function. The pop
  unlinks, releases the homes in the target's clear order (the `trace_enter_slot` value carries
  the home count and that order), releases function and code, and returns the arena top.
- A **stateful activation** (generator, coroutine, async generator) keeps one persistent record
  in its task's sidecar, written once when the task is built; each resume links it and each
  suspension unlinks it inline (slice 2 below).
- When the arena chunk fills, the runtime links the same function and code as the
  inline push. Caller metadata such as a reassigned `__module__` remains visible.
  A source definition captures the current `__name__` from its globals each time
  it runs, including when its code slot already holds a code object.
- **Every other frame** (a module or class body, a runtime-implemented Python body, an entry
  with no handed function) is linked by the runtime
  (`molt_frame_record_enter`) as an owned record whose namespace block sits below its header.
- A pop enters the runtime (`molt_frame_record_exit`) only when the record's flags word is not
  zero: an observer attached a frame payload, the runtime owns the record, or it opened an arena
  chunk.
- Zero-argument `super()` reads a synchronous frame as CPython's `super_init_without_args` does:
  "no arguments" is `co_argcount == 0`, argument zero is home 0 and the class cell is the home of
  the code's `__class__` free variable. Such a frame publishes no context. A stateful frame
  publishes none either: `super()` reads its task payload's first parameter slot (its cell once
  the prologue published one) and its closure's `__class__` cell. `molt_frame_context_set`
  remains for class-body frames only.

`molt_trace_enter_slot`, `molt_trace_exit`, `molt_frame_homes`, `FRAME_STACK` and
`TRACE_FRAME_PUSH_STACK` are deleted. The original sketch follows the slice-2 notes.

**Synchronous home forwarding (HF-847).** The shared TIR pass forwards an entry
read to the published SSA view of the same home. It can follow the normal edge
of the frame reservation check if every transferred parameter still reaches
its store and no owner can be released on the edge. A writer, asynchronous
poll or potentially finalizing overwrite ends the proof. The frame record
keeps its published bindings for observers. A boxed view of a wide integer
shares the same owner as its home.

On the imported integer loop, interleaved release LLVM measurements on ARM64
macOS fell from 226.00 to 37.01 retired instructions per iteration. Pinned
CPython 3.15.2 used 938.08 in the same comparison. The optimized loop and the
inlined helper lost their call and home-reload relocations. Generic arithmetic
remains for other inputs. The arbitrary-precision input and computed frame
writer, withdrawal and restoration matched the reference. These counts cover
the executed loop and leave broader application performance open.

**Slice 2: stateful activations inline (landed 2026-11-16, lane resume-cost).** A stateful
activation keeps one persistent record, as CPython keeps `gi_iframe` in the generator. Its six
header words live in the task's sidecar (`MoltAuxSidecar.frame_record`), so compiled code finds
the record base as the sidecar address the task header's aux word holds plus
`SIDECAR_FRAME_RECORD_BASE_OFFSET`. The record is written once, with the task's frame context
(`records::init_stateful`): the task in its `function` word and its code, both borrowed, flags
exactly `FRAME_RECORD_STATEFUL`. A poll's entry (`trace_enter_slot` value
`FRAME_ENTRY_STATEFUL`) links it (`record.prev = frame_top; frame_top = record`) and every exit
unlinks it, both inline from one generator pair (`frame_record::generate_stateful_frame_link`
and `generate_stateful_frame_unlink`) that Cranelift and LLVM select; a task without code takes
the runtime entry. The record owns nothing and takes no reference on a resume: the resumer's
reference keeps the task alive, as in CPython. Its location word persists across suspensions,
so `gi_frame.f_lineno` and the bindings payload read it there; the separate saved-location word,
the per-resume payload attach and location lending are deleted. A stateful record's namespaces,
bindings and payload are its task's. A stateful frame publishes no `FRAME_CONTEXT_SET`: the
frontend emitted one at entry and after every resume, and `super()` now reads the payload's first
parameter slot and the closure's `__class__` cell at call time
(`activation::activation_python_context`), as a synchronous frame reads its homes. The resume
invocation handoff (`FrameInvocationGuard::for_activation`) is deleted with its last consumer.
Differential cells: `stateful_frame_zero_argument_super` (new: rebinding, `del`, a captured
argument, a coroutine, an async generator, a genexpr and an argument-less generator),
`frame_record_observed_frames` and 193 generator, coroutine, frame, traceback and
exception-across-resume cells fail on native and LLVM exactly where main (edc353f0e7) fails.
Instructions retired (release, macOS arm64, median of 3, per operation minus a `print(0)`
baseline; benchmarks whole run):

| program | LLVM before | LLVM after | Cranelift before | Cranelift after |
|---|---:|---:|---:|---:|
| `gen_for` (one 10-item generator, per call) | 41,525 | 31,535 (-24.1%) | 43,389 | 33,415 (-23.0%) |
| `gen_long` (per call) | 41,546 | 31,553 (-24.1%) | 43,416 | 33,517 (-22.8%) |
| `await_plain` (`await leaf(i)`, per await) | 23,082 | 21,682 (-6.1%) | 23,402 | 21,927 (-6.3%) |
| `await_sleep` (`await asyncio.sleep(0)`) | 87,307 | 82,763 (-5.2%) | 105,126 | 100,372 (-4.5%) |
| `bench_generator_chain` | 2,869.9M | 2,012.8M (-29.9%) | 3,212.4M | 2,366.7M (-26.3%) |
| `bench_generator_iter` | 200.9M | 183.7M (-8.5%) | 211.7M | 194.5M (-8.1%) |
| `bench_async_await` | 624.1M | 618.9M (-0.8%) | 666.5M | 661.0M (-0.8%) |

CPython 3.12 (-I) runs `gen_for` in 7,282 instructions per call, so Molt still runs 4.3x more.
What remains, from a sampled `gen_long` profile after the slice (LLVM, 2,597 self samples): the
activation exception scope (`ActivationExceptionScope` enter and exit, depth alignment, the
compiled `exception_stack_enter`/`depth`) about 24%; the poll call's scaffolding
(`CompiledScopeFrame` enter and validate, the cancellation and direct-exception checks) about
12%; and, once per generator, its completion and death (`take_activation_bindings` rebuilt the
code's slot names into a hash map; `task_detach_owned_edges` probes six address-keyed task maps
under mutexes) about 13%. For `await_plain` a coroutine's death is the largest single cost (42%
of samples before this slice). The poll still reads and writes its state word through
`molt_obj_get_state`/`molt_obj_set_state` runtime calls.

A poll's binding names are fixed at compile time, so the layout now keeps each binding's code
slot once (`StatefulLocalsLayout.code_slot_map`), and a finishing activation maps its bindings
without hashing names. Instructions retired against slice 2 (same method): `gen_for` 31,560 to
29,386 per call on LLVM (-6.9%) and 33,435 to 31,214 on Cranelift (-6.6%); `await_plain` 21,677
to 20,140 (-7.1%) and 21,945 to 20,395 (-7.1%).

**Stateful frame values (2026-11-16, lane coroutine-split).** The frontend lowers a generator,
coroutine or async-generator body like any function: values plus explicit suspensions. It places
no frame slot for a value that crosses a suspension; the 83 `is_async()` branches fell to 43 and
the 35 `_new_async_internal_slot()` calls to 2. One pass at the TIR lift
(`molt-passes/src/tir/lower_from_simple/frame_split.rs`), before SSA construction and shared by
Cranelift and LLVM, computes the names live across each suspension, gives each its own slot,
stores a name with one definition once after it, reloads after each resume entry and releases a
slot where its value dies. Constants and prologue values keep one definition (the prologue runs on
every entry). The poll's object defines the frame size as a data symbol that task trampolines load
(`molt_ir::code_slots::stateful_frame_size_symbol`). Design and decisions:
`docs/design/typed_suspension_state_machines.md`, phase 2, slice 1. Instructions retired (release,
macOS arm64, median of 3, base e6bac83fe7 against 8e461d6b13):

| program | LLVM before | LLVM after | Cranelift before | Cranelift after |
|---|---:|---:|---:|---:|
| `gen_for` (one 10-item generator, per call) | 49,059 | 43,537 (-11.3%) | 53,335 | 45,475 (-14.7%) |
| `gen_mod` (per call) | 52,990 | 47,452 (-10.5%) | 56,826 | 48,814 (-14.1%) |
| `bench_generator_chain` | 2,956.1M | 2,973.3M (+0.6%) | 3,322.9M | 3,311.0M (-0.4%) |
| `bench_generator_iter` | 122.3M | 121.6M (-0.6%) | 134.5M | 132.2M (-1.7%) |
| `bench_async_await` | 547.9M | 542.9M (-0.9%) | 583.8M | 577.0M (-1.2%) |

CPython 3.12 (-I) runs `gen_for` in 7,282 instructions per call, so Molt still runs 6.0x more. The
range loop now counts; the rest is per-resume runtime work this slice does not touch: the
frame-record enter and exit, the activation exception scope, thread-local reads and literal
lookups (HF-854's profile; slice 2 above, HF-856). Python locals of a stateful body still live
in public frame slots and every slot holds a boxed word (HF-229).

Two step-2 measurements are also still open: WASM instruction rows (WASM runs the differential
cells but has no instruction row) and atomic-refcount builds, where the record's two retains and
each home release are runtime calls.

A function whose frame can be observed keeps a `FrameRecord` in its own native stack frame (on
WASM, in the shadow stack):

```
FrameRecord { prev: *FrameRecord, code: CodeId, function: *Function, location: u32,
              flags: u32, homes: [Value; plan.home_count] }
```

- **Push** (prologue): `rec.prev = ctx.frame_top; rec.code = K; rec.function = callee;
  ctx.frame_top = &rec` — four stores, no reference counts. The record borrows the function and
  its code: the call site keeps the callable alive until the call returns (it releases the
  callable after the return today). Globals and builtins come from the function, as
  `_PyInterpreterFrame` borrows `f_globals` and `f_builtins`. Materialization takes strong
  references.
- **Pop** (epilogue and every exit edge): `ctx.frame_top = rec.prev` — one store, plus the
  copy-out below when `flags & MATERIALIZED`.
- **Location**: before an operation that may raise or may observe frames, one store of a 32-bit
  location index into `rec.location`. The index selects (line, col, end_col) from a static
  per-code location table, decoded only when a traceback or `f_lineno` needs it (CPython
  `Objects/locations.md`; HF-261). Native may later derive the index from the return address and
  drop the store; WASM keeps the store.
- **Homes** are the record's own slots. In stage 1 every local store still writes its home, as
  today, but as a plain store that cannot raise and needs no check. Stage 6 writes homes only at
  observation points.
- **Argument-zero context** (`super()`, `__class__`) is written only by functions whose body uses
  zero-argument `super` or `__class__`; the frontend already knows this (`class_cell` in
  `frontend/lowering/function_lifecycle.py`).
- **Frame objects** materialize on observation: traceback construction, `sys._getframe`,
  `f_back`, `inspect.currentframe`, `locals()` and C-API `PyEval_GetFrame`. Materializing sets
  `MATERIALIZED` and links the object to the record. On pop, a materialized record copies its
  homes and location into the frame object, which then owns them (`Python/frame.c:take_ownership`).
- **Generators and coroutines** keep their record in the task payload, as CPython keeps
  `gi_iframe` in the generator; resume links it to `ctx.frame_top`, suspend unlinks it.
- **Module globals for name reads** come from `rec.function`'s globals (CPython reads
  `frame->f_globals`), which replaces `frame_stack_active_globals_bits()`.

Which functions need no record at all: a function that cannot raise, cannot call unproven code and
cannot suspend (a leaf over proven scalar operations) has no observer. The frontend computes
`FramePlan::None | Record { home_count, uses_class_cell }` from TIR effect facts.

**Invariant I1 (observational equivalence).** Every frame observation returns what the eager model
returns: the chain of `f_code`, `f_lineno`, `f_back`, `f_globals` and the traceback lines, and
`f_locals` at the observation point. Typed state machine for a record:
`Unobserved → Materialized → Detached` (detached means the native frame returned and the frame
object owns the copied state); no transition skips a state, and only `Materialized` may detach.
Check: the existing traceback, `sys._getframe`, warnings `stacklevel`, logging `findCaller`,
generator and `super()` differential tests on native, LLVM and WASM, plus a new property test that
raises at random depths and compares the full traceback (file, line, column carets) with CPython.

#### Executing source locations (HF-764)

The location migration can precede the full native-stack record migration. Reuse the existing
stable-address, chunked frame-home arena and lazy binding owners; do not introduce another frame
registry or a location cache. This design is reviewed but does not establish implementation or
backend qualification.

The frontend must preserve each executable expression's start/end line and columns, including
multiline expressions. At serialization, one deterministic location table belongs to each Python
code slot, including its inherited module chunks. Emit the table at code creation, using the
documented [CPython location encoding](https://github.com/python/cpython/blob/v3.12.0/Objects/locations.md).
The emitted program never reparses source files to recover a location. A typed `LocationId`
selects a row; `f_lasti` is twice that index, so `co_positions()[f_lasti // 2]` describes the
executing site. It does not emulate CPython's version-specific bytecode offsets. Differential
oracles compare the selected source coordinates rather than the representation-specific integer.
An arbitrary positive offset is insufficient evidence.

An explicit `frame_set_location(LocationId)` publishes before operations that may raise or observe
Python state, and before every source return, yield, suspension and exceptional exit. The
frontend emits it conservatively; the cost addendum below ("Location publication cost") removes
every publication that no reader can observe, and an Origin edge materializes its own site.
Only an existing proven pure, non-throwing, non-callback effect fact permits omission; missing
facts are conservative. The opcode has no SSA operands/results, a nonnegative immediate, no Python callback
or exception, and an impure side effect. Use the current conservative memory-effect representation
if it cannot distinguish frame-observation memory. Optimizers may coalesce adjacent redundant
publications only when every incoming path already carries the required location; they cannot
move a publication across an observation, failure or terminator. An exceptional check preserves
the known location on its normal fallthrough, so an identical fallthrough store is redundant.
Its exceptional target resets location knowledge; the first observing operation publishes
its source site. Other control-flow boundaries reset that knowledge conservatively.
Backend-generated exits retain their originating source terminator's location.

Region labels, jumps, try markers and non-callback exception-state transport do not
publish a new source site. Their structural adjacency is part of the region model.
The frontend derives non-observing controls from the generated control, callback
and automatic-check facts; throwing guards remain observers. Compiler-owned home
restoration forwards the incoming location to any release callback instead of
publishing synthetic scope coordinates. Ordinary binding writes retain their
publication obligation. Await resumption retains and clears its hidden result
carrier before taking an error edge. A fresh post-resume owner keeps the awaited
task alive while its hidden slot is cleared. The receiving Origin transfers
directly to the lexical handler; the owner's normal release or canonical
exception-edge release follows capture, before authored cleanup proceeds.

Reserve a raw location word beside each executing frame's binding homes, even for module bodies
and frames with no local slots. The existing home-base lend supplies its address once per
invocation, only after successful entry; inherited chunks borrow that same frame's storage.
Native, LLVM and WASM lower publication to a plain store at one canonical ABI offset. The borrowed
pointer escapes to the runtime owner: LLVM cannot treat it as private/noalias, and runtime calls
that observe it cannot be marked `readnone` or `inaccessiblememonly`. Retire the replaced line and
column update calls together with their consumers. Optional line-debug diagnostics do not own
frame locations. Measure both the stores and deleted calls before claiming a cost improvement.

Frame objects read the current location through one shared lazy activation owner, as their locals
views already share binding storage. Materializing a view must not copy a permanently stale
`f_lineno` into its dictionary. Before stack storage retires, freeze the last location in the
shared owner and detach its borrowed address, before releases can reenter Python. Retained frame
views then remain valid after return, recursion and arena reuse. Unobserved ordinary execution
adds no per-call heap allocation. Include every owned edge in GC traversal, destruction and
runtime teardown; never retain a pointer into a movable frame-stack vector.

Stateful activations preserve their location in the existing task auxiliary frame context:

- **Created:** the task owns its explicit entry location and optional lazy view. CPython 3.12's
  unstarted generator reports offset zero and the defining line; it is not an ordinary frame with
  an absent location (`-1`).
- **Running:** successful entry copies the saved location to arena storage and reattaches any
  existing view. The active entry keeps the task alive, and observations share the same owner.
- **Suspended:** save the latest location in the task context and redirect the view to that saved
  word before unlinking and returning arena storage. Save it even when no view exists.
- **Completed:** freeze retained views before task storage retires; new `gi_frame`/`cr_frame`
  observations return `None`. Close, throw, failed resume, GC and destruction follow the same owner.

Traceback membership is an independent obligation of exception propagation. Each selected entry
must retain its particular activation's shared frame owner and freeze its location before
`finally` or cleanup changes the live site. Code identity cannot identify an activation under
recursion. `tb_lineno`/`tb_lasti` decode the frozen site while `tb_frame` can continue moving.
Do not reconstruct offsets by matching only a line or selecting its widest span.

The native location prototype exposed a membership defect: propagation through `finally` retains
the raising frame but omits the module's receiving call site. The settled correction follows
[CPython 3.12's event model](https://github.com/python/cpython/blob/v3.12.0/Python/ceval.c): `error`
calls `PyTraceBack_Here`, while `exception_unwind` skips it. Every exceptional check carries a
static, typed kind generated from the opcode authority:

- **Origin:** an operation fails, a call/await/yield-from receives an error, explicit raise,
  bare raise without an active exception, or throw/close injection. Prepend exactly this activation
  at its frozen location to the exception's current traceback, on the taken error edge only.
- **Unwind:** valid bare raise, finally/with/except cleanup reraising, unmatched handler dispatch,
  synthetic follow-on checks, exceptional loop breaks, finally pending polling and pending-error
  function exit. Forward the exception without adding an entry.

No deduplication or runtime propagation-episode state exists: repeated Origin events through one
activation produce repeated entries. Capturing the current traceback honors editing and
`with_traceback`; valid bare raise preserves those edits while the receiving caller's Origin adds
its call site. A runtime helper suppressing a callback error takes no caller error edge.
Delete eager nearest-handler range capture; it cannot remain a fallback. Split any check that
joins pending sources of different kinds, and reject unclassified/mixed checks in the verifier.
All five backend consumers match both kinds. Origin capture is cold; the normal path adds no call.
Compiler transport carries a typed producer-source Unwind fact through serialization and TIR,
preserving pending source provenance across frame-context restoration and module-failure
bookkeeping. Conservative runtime failure effects do not by themselves manufacture Python
Origin events. Authored guarded bodies keep their own handler, source loops check their failing
operations, and await captures its received Origin before forwarding cleanup. The verifier uses
these producer facts at joins; runtime custody and effect analysis retain their conservative rules.

Two independent, serial read-only design reviews required explicit terminal publication, stateful
view reattachment, exception capture timing and membership, and optimizer memory effects. The
location contracts above incorporate those findings; the parent's event model settles the
second-round propagation findings. Required independent adversaries cover retained views
ending with a pure return, multiline and same-line expressions, callbacks inside optimized loops,
recursive activations, internally caught and propagating exceptions, bare/explicit reraising,
cleanup that raises a new exception, and retained views during resumed callbacks after arena reuse.
Include repeated traversal of one caller by the same exception, and bare reraising after clearing
or editing its traceback; compare chain multiplicity as well as order and coordinates.
Compare exact positions and traceback membership/identity with CPython, on native, LLVM and WASM.

Qualification also requires the owning loop/per-op and recursion/per-op instruction A/B, with
identical source/toolchain/profile/workload identities and the primitive authority's minimum five
paired samples and axis noise bound. An increase beyond that bound blocks acceptance; an increase
inside it is inconclusive, not a win. Repeat only an affected unresolved cell. Do not change the
performance ratchet or methodology to admit a candidate. Record runtime calls, whole-program time,
memory and binary size alongside counters. Generated synchronization, touched-reader checks and
the landing precheck remain separate required evidence.

#### Separate normal completion from exception dispatch (HF-764, 2026-11-06)

General `try` and `try*` lowering with handlers must preserve separate normal and
exceptional entries. Successful completion closes its region and jumps directly to the
continuation containing `else` and normal-finally work. The exceptional landing closes
its region and enters handler dispatch directly. Only that landing reads the raised slot
for dispatch; successful completion executes no pending-slot observer, comparison,
negation or branch for dispatch. Existing normal-finally observers remain unchanged.
Preserve the existing handler bodies, async exception-slot
stores, finally context and cleanup ownership. Handler-less `try/finally` retains its
marked pending observer. The specialized synchronous split remains the normal form for
its existing subset.

This establishes the existing invariant at the producer: valid general try lowering
verifies, every executable Origin is captured exactly once, and a real mixed-source check
is rejected. The shared verifier and its physical custody traversal need no predicate
projection. Previously the general lowering joined normal and exceptional completion,
then branched on a pending-slot None test. The verifier conservatively explored both arms,
allowing an exceptional Unwind into the normal `else` arm and deriving Mixed at its first
potential failure. The producer split removes that infeasible path from the CFG itself.
It also makes normal `try*` completion enter `else` and normal-finally work before cleanup.

All backends consume the same producer split. Qualification must cover synchronous,
async, module and exception-group forms, failure in `else`, matched and unmatched handlers,
nonlocal exits, and finally precedence against CPython. Existing exception and traceback
oracles, including the three frame differentials, own observable membership, multiplicity
and frozen coordinates. Keep physical region/MatchRef ownership and the async captured
exception slot intact across suspension. Measure a try-heavy program's instructions,
compile time and artifact size before and after; removal of dispatch work is not itself
a measured performance result.

Equal normal and exceptional destinations do not make a check transparent: an Origin
captures a traceback entry. Frontend check/jump threading may remove only an Unwind check
with no payload or asynchronous-work marker and no lexical-handler or landing destination.
Plain jump threading remains eligible. A failing operation in `else` must still create its
own Origin; matching destinations are not an oracle for event redundancy.

The verifier-side SSA predicate proposal is rejected: it would add freshness/presence
machinery, require preservation across optimization and drop pipelines, and weaken the
existing producer-split contract. Marked-finally-observer transition gaps and detection of
an Origin dropped before return are separate findings; this correction does not change
their verifier rules or runtime semantics.

#### Location publication cost (HF-764 correction, 2026-11-04)

The owner's acceptance: the loop primitive costs no more instructions per iteration than base,
recursion keeps its gain, and every semantic proof stays green.

**Measured anatomy.** Loop primitive, N=1,000,000, `otool -tV` of `_loop__run`. Retired
instructions rose from ~367.9 to ~401.7 per iteration (+33.8). The executing loop is the
guarded counted range loop (`molt_guard_builtin_bindings` admits it), not the generic
`molt_iter_next_unboxed` loop beside it. Its hot path is 128 instructions in base (22 loads,
12 stores, 9 calls) and 163 in head (41 loads, 20 stores, 9 calls): +35, which matches the
counter. The generic loop also grew (104 to 128) but does not execute. Head adds 36 instructions
and drops 1 register move:

1. Six publications per iteration (`frame_set_location` 6, 6, 7, 9, 8, 6): 16 instructions. They
   precede the header `lt`, the store of `i`, two binding reads, `inplace_add` and the latch
   `add`. None of these can run Python code: the operands are exact ints, and the stores
   release only ints.
2. Six reloads of the frame-home base from a spill slot. Cranelift hoists the loop-invariant
   location constants 7, 8 and 9 into callee-saved registers; the home base loses its register.
3. Three pending-exception reads that base does not execute, 4 instructions each, and one spill
   of the `lt` result for the first: 13 instructions. See M3.
4. One reload of the loop bound from a spill slot (register pressure).

**M1. An Origin edge materializes its own site.** An Origin check observes the failure of one
operation, so its location is a constant when one publication reaches it on every path. The
placement pass (M2) computes it with a forward reaching-publication analysis over the
conservative stream and records it on the check as the TIR attr `frame_location`; SimpleIR
carries it as `OpIR.frame_location`. The schema rejects it on any operation that is not an
Origin check. On the taken Origin edge, native, LLVM and WASM store the constant into the
frame's location word, then call `molt_exception_frame_origin`. On a check marked
`async_work_poll`, they also store it at the start of the cold service path, because a pending
call or signal handler is Python code that can read the frame. A check that no single
publication reaches gets no attr and stays a reader. The normal path has no store. WASM needs
no return address: the store is explicit.

**M2. One placement pass deletes unobservable publications.** `frame_location_placement` is the
last pass of the terminal drop pipeline, so it sees final types and inserted releases. It is a
backward liveness of the location word over the CFG, exception edges included.

- *Writes:* `frame_set_location`; the taken edge of an Origin check, and the service path of a
  poll, that carry `frame_location`; function entry. The runtime writes ABSENT at a fresh frame
  entry (`FrameBindings::enter`) and restores the saved word at a resume, so the word never holds
  another code object's LocationId.
- *Reads* (fail-closed: an operation is a read unless the facts below clear it): (a) an
  operation whose typed effects (`op_effects_with_types` over the exact scalar map) may call
  Python, except the release callbacks in M2.1. Native frame introspection (`getframe`,
  `frame_locals`), warnings and attribute access are calls or carriers outside
  `callback_free_copy_kinds`, so they are reads; (b) a state-machine opcode
  (`opcode_is_state_machine_table`: suspension saves the word, resume restores it); (c) a
  `Return` terminator. Every frame-retiring path ends in one and first runs `trace_exit`, also a
  read: normal return, the pending-error exit, generator completion and backend-generated exits
  alike. So a `finally` body's last publication before an exceptional exit stays live; (d) an
  Origin check or a poll without `frame_location`.
- An Unwind edge forwards the handler's liveness unchanged. A `TryStart` edge needs no term:
  only `Raise` transfers through it (WASM native EH), and `Raise` is a read (an operation, not a
  check; its transport check is Unwind).

The pass deletes each publication that no read can observe. Liveness preserves the word's value
at every read, so every remaining reader sees what the conservative stream showed it. The pass
only adds attrs and deletes publications, so it is idempotent. Inlining cannot mix two code
tables in one word: the TIR inliner refuses any callee with an execution context
(`inliner/eligibility.rs`). A typed target lowering feature, `cold_origin_frame_location` in
`SimpleIrLoweringFeatures`, gates the pass. It commits a backend to both cold stores and is true
for native, LLVM and WASM.

**M2.1. Which release callbacks read the location.** A release can start a finalizer
(`__del__`, a weakref callback) that reads the frame. Two releases are not reads:

1. `DecRef` of a temporary. Drop insertion places it at the value's last use, which is not a
   CPython release point, so the statement in which such a finalizer runs is not a CPython
   contract today. Its finalizer sees the frame's last surviving publication.
2. A frame-home store or clear (`frame_home_store`, `frame_home_clear`) whose previous binding is
   proven finalizer-free: unbound or an exact builtin scalar. A forward slot-content analysis in
   the pass proves it. The activation's own entry (`trace_enter_slot`) starts a fresh
   synchronous frame with every home unbound (the arena zeroes them); a stateful or inherited
   frame starts unknown. A store records whether its value is an exact scalar; a clear or take
   leaves the home unbound. A `frame_locals_set` makes every home unknown.

   Where the closed program can rebind a local through a PEP 667 frame proxy, the shared
   slot-content analysis supplies no finalizer-free binding proof. A release at a later
   compiled rebinding therefore sees that rebinding's location. Other activations retain the
   slot proof across callbacks, including an `operator.index` callback in a counted loop.

Every other release keeps its read: rebinding or `del` of a value not proven finalizer-free
(`ResourceWarning` lines depend on it), `DeleteVar` and `CustodyEnd`. The classification is
typed: `op_kinds.toml` lists `temporary_release_opcodes` (`DecRef`) and
`binding_release_copy_kinds` (`frame_home_store`, `frame_home_clear`, whose only Python
callback is releasing the previous binding of home `value`), rendered as exhaustive
predicates; the generator rejects a member whose callback capability is false. Out-of-band
observers, such as `sys._current_frames` or faulthandler from another thread, see the last
surviving publication. That is a second explicit boundary; CPython's own answer there depends on
where the eval loop yields.

**M3. Restore base's check set in the counted range loop.** The lane removed the range loop's
check suppression, so the frontend now emits an Origin check after the header `lt`, after the
loop-variable store, and after the latch `add`; TIR keeps three of them, because Copy carriers
(`frame_home_store`, `line`) are conservatively may-raise and the `stop` bound (an
`operator_index` result) has no exact type. That index machinery cannot raise: `range()` bounds
come from `_emit_range_bound` (an exact int, or `operator.index`, whose result has exact type
`int` since CPython 3.10); the index starts at an exact int and adds an exact-int step, and an
overflow promotes to a big int instead of raising; a simple-name binding stores memory, and a
finalizer error during its release is unraisable. Resource exhaustion is outside the semantic
exception lattice (`op_kinds.toml`). So the frontend restores base's suppression scopes around
the header (`loop_start`, `loop_index_start`, `lt`, `loop_break_if_false`, simple-name binding)
and the latch (`add`, `loop_index_next`, `loop_continue`), byte for byte. The scope marks those
operations `exception_source = unwind`, which the event verifier accepts: they produce no Origin
event. Non-simple targets stay outside the scope, as in base. A frontend test pins the absence
of checks in that machinery.

**M4. Two typed facts the placement pass needs in that loop** (found when M2 first ran: it kept
two publications per iteration).

1. The header `lt` compares the index with the `operator_index` result. TIR had no exact type for
   that result, so `lt` could call Python and stayed a read. `operator.index` returns an exact
   `int` (CPython 3.10+, `PyNumber_Index`). `op_kinds.toml` now lists
   `operator_index` in `exact_scalar_result_copy_kinds`; the exact scalar solver gives the result
   `BigInt`, an exact int of any magnitude with a boxed carrier, as it does for `ConstBigInt`.
   The representation plan floors integer names to `MaybeBigInt`, so no consumer unboxes it
   without a range proof.
2. `binding_alias` only retains its operand (+1). It joins `callback_free_copy_kinds`.

**Invariants.**

1. At every read, the word holds the value the conservative stream held there (M2 liveness),
   except a finalizer of a release that M2.1 exempts, which sees the last surviving publication.
2. An Origin capture records the failing site's own LocationId on native, LLVM and WASM when one
   publication reaches its check, and otherwise reads the preserved word (M1).
3. Measured gate, per backend: the normal path of a loop whose operations cannot call Python,
   except through M2.1 releases, contains no location store. The absence of home-base reloads
   is a register-allocation outcome; the `otool` count gates it on native. On LLVM and WASM the
   cold constant is an immediate at its use.
4. A target without `cold_origin_frame_location` runs no placement pass.

**Consumers.** SimpleIR schema and transport (`ir.rs`, `ir_schema.rs`, SSA lift,
`lower_to_simple`, `addressed_program.rs`); `op_kinds.toml` and the generators (three new lists, one `callback_free_copy_kinds` entry);
`target_info.rs` (feature); the exact scalar solver (`exact_scalar_result_copy_kinds`); the pass
and its pipeline slot; native `exception_control.rs`,
`scalar_carriers.rs` and the frame-home lend predicate; LLVM `op_dispatch.rs`,
`value_materialization.rs` and the lend predicate; WASM `emission.rs`, `pending_work.rs`, both
check emitters and the lend predicate; frontend `loop_lowering.py` (M3). A function whose last
publication the pass deletes still lends its homes when a check carries `frame_location`.

**Tests.** Pass unit tests: a counted loop of exact-int operations keeps no publication; a call
keeps its publication; a release-only store of a finalizer-free binding does not, and one after
a call does; `Return`, a state-machine opcode, an Origin check reached by two different
publications, and an Unwind edge into an observing handler each keep the reaching publication;
an Origin check reached by one publication gets that `frame_location`. A frontend test: the
counted range loop's header and latch emit no exceptional check. A differential case with
`range()` bounds beyond 64 bits guards M4.1. The nine core cells (frame
fields, lifecycle, event adversaries on native, LLVM and WASM), the whole
`tests/test_python_execution_frame.py` and the frontend location witnesses stay green. Cost:
loop and recursion instructions-retired A/B against `origin/main`, N=1,000,000, five pairs, and
the static hot-path count from `otool`.

**Prior art.** HotSpot and V8 record a bytecode index at each call site and recover it at
observation (PcDesc, safepoint tables); Go recovers lines from return PCs (`pclntab`). They pay
nothing on the hot path but need a readable return address. WASM cannot read one, so Molt keeps
explicit stores and moves them to the reads, as LLVM's dead-store elimination does for any
memory location whose loads it can see.

**Review record.** One fresh-context Goldfish design review (egm-design, 2026-11-04) raised two
blockers and six majors. Adopted: every frame-retiring path is a read (c); entry is a write and
the runtime initializes the word; fail-closed reads; the inliner fact; `frame_location` computed
in the pass, not copied from the frontend; M2.1 narrowed from all releases to temporaries and
proven finalizer-free bindings, with the PEP 667 boundary stated; M3 made concrete; Invariant 3
made a measured gate. Not adopted:
passing the LocationId to `molt_exception_frame_origin` as an argument. It is the same constant
in a register, so it neither removes the hoisting risk nor the poll-path store, and it changes
the runtime ABI of five backends.

### 4.4 Exceptions

Molt keeps the error-return protocol: a failing operation sets `ctx.pending_exception` and returns
a sentinel; the caller tests it. This is CPython's C protocol, Cython's and mypyc's. The protocol
costs one load and one branch per may-raise operation and nothing per call beyond that.

**Refuse Itanium-style landing pads for Python exceptions [I].** Table-driven unwinding (Codon uses
LLVM's) makes the non-raising path one branch cheaper but makes each raise cost a two-phase native
unwind. Python raises often (`StopIteration`, `KeyError`, `AttributeError` under `hasattr`,
`getattr` defaults), and CPython's raise-and-catch is 2,038 instructions. Keep CPython's trade:
zero-cost `try` (no instruction for entering a `try` block, exception tables in CPython
`Objects/exception_handling_notes.txt`), cheap raise. In compiled code a `try` already costs
nothing until a check fails; the handler is the branch target.

Changes:

- **Checks only where an operation may raise.** TIR purity facts (`op_kinds.toml`
  `primitive_operator_effect_cases`) decide; frame-home stores and location stores are `nothrow`.
- **Lazy tracebacks.** On the error edge out of a frame, compiled code appends `(rec.code,
  rec.location)` to the in-flight exception's traceback buffer (mypyc `CPy_AddTraceback`; CPython
  `PyTraceBack_Here` at `Python/ceval.c:941`). Python traceback objects and frame objects
  materialize when code reads `__traceback__`, `tb_frame` or `f_locals`, or when the exception
  reaches the top level.
- **Native exception classes.** Builtin exception classes are native Molt classes with native
  `__new__`/`__init__` slots; construction from compiled code is
  `alloc_exception(ctx, CLASS_HANDLE, args)` with generated class handles (HF-207). Exceptions never
  pass through the CPython-ABI bridge unless C code observes them.
- **Handler match** compares the pending exception's class pointer with the handler's class handle,
  with a subclass walk on miss.

**Invariant I2.** The non-raising path of a `try` body executes no instruction that a body without
`try` would not execute. Check: anatomy of a function with and without `try` around the same body
must be equal in hot-path instructions (gate in the anatomy tool).

### 4.5 Compile-time binding and inline caches

- **Module globals.** Each module has a slot array; its `__dict__` maps names to slots (CPython's
  dict keys and `LOAD_GLOBAL_MODULE` keys-version index; mypyc's static module attributes). A
  global read at a site is `load slot[k]` plus an unbound check. Writes through `globals()`,
  `setattr(module, ...)` or `module.__dict__[...]` go through the slot. Builtins read through a
  slot whose cell the module's builtins scope owns, guarded by a builtins version.
- **Attributes.** A site with a known class (`ClassId` from the binding flow) and a fixed layout
  lowers to: load the object's class pointer; compare with the expected class; load or store field
  `j` at a generated offset. A miss calls the runtime, which updates the site record in a data
  section (V8 hidden classes; HotSpot field offsets; CPython `LOAD_ATTR_INSTANCE_VALUE`). Stores
  apply the class's attribute protocol fact (ee15359a6): plain classes take the inline store, data
  descriptors take the slow path.
- **Methods.** `obj.m(args)` with a class-version guard lowers to a native call of the resolved
  function with `self` as argument zero: no bound-method object, no name hashing (CPython
  `LOAD_ATTR_METHOD_WITH_VALUES` + `CALL_PY_EXACT_ARGS`).
- **Constructors.** `C(args)` with a proven or guarded class whose `__new__` is `object.__new__`
  lowers to inline allocation of the class layout and a native call of `C.__init__$n(ctx, self,
  args)` (CPython 3.13 `CALL_ALLOC_AND_ENTER_INIT`).
- **Module attributes.** A closed-world proof binds `m.f` at compile time: a published intrinsic
  called with its exact arity is one direct call, with no lookup and no guard (section 4.5a,
  first consumer). Unproven reads keep the generic path, with a build diagnostic naming the blocker.
- **Names.** Attribute and method names are interned name handles in the op format (typed keys,
  HF-202), never `(ptr, len)` bytes.

**Implementation (lane module-slots, 2026-11-11).** A module's layout is the sorted
non-dunder names its own code reads, writes or deletes as globals; the module registry
(schema 6) carries it. The namespace dictionary owns every value; its slot table mirrors
them inside the dictionary's commit primitives (insert, replace, remove, compaction,
reset), with a row-to-slot inverse so a replacement needs no probe. A non-exact-`str` key
degrades the table for good. It clears the values and row indices in place.
A base already held by a caller remains valid and all reads and stores take
their by-name paths. Compiled reads: `GlobalSlotBase` (one runtime call per
activation, merged by GVN and hoisted by LICM; the frame's globals table when it uses the
site's layout, else an all-unbound array sized to the widest layout in the active
registry) and `GlobalSlotGet`, whose meaning is the shared
`molt_codegen_abi::global_slot` generator. Stores replace the dictionary row by slot
index (`molt_global_slot_set`). A cell-eligible module has no slot table: its globals are static
cells (section 4.5a). Free-threaded runtimes take the by-name path. The base
becomes inline loads once the frame record exposes the function's globals (stage 1).

The Rust image producer takes the sorted, non-dunder local and explicit
global names from each source module's top-level symbol table. One vector
binds initializer and nested code, enters the registry digest in order and
moves into the body owner's registry row. A spec-only alias, a namespace
parent and a native provider contribute no layout.
Each index names a guarded
lookup. Conditional definitions, deletion, rebinding and builtin fallback
remain observable. Static cells, initialized reads and direct calls each
require their own stronger proof (HF-1294).

**Implementation (method sites, 2026-11-12).** Every `LoadMethod` and the `CallLoadedMethod`
that consumes its whole pair share a site index (`method_sites` in the terminal phase, gated by
the TargetInfo fact `method_sites`: Cranelift, LLVM and WASM). The index names the site's record,
a writable data object the backend emits with the generated image
(`molt_codegen_abi::method_site`): class word, header shape (aux kind and size class), class
layout version, instance-dictionary offset, function, call plan (fixed-arity entry, arity, up to
two trailing defaults) and the attribute name. The record owns its class, function, defaults and
interned name. The meaning is two generators that every backend lowers through its frame builder:

- Load: the receiver is an object; its header shape and masked class word equal the record's; the
  class's layout version equals the record's; its dictionary word, when the class has one, holds
  no dictionary. Hit: `[record.function, receiver]`, both retained. Miss:
  `molt_method_site_load(record, receiver, self_out)`, which interns the name on the site's first
  miss, resolves the method (`object_method_ic_resolve`), checks the instance tier, and fills the
  record when the resolution can repeat (class-inline header, no inferred field of the name, the
  primary GIL runtime, the type epoch stable across resolution). An instance dictionary that does
  not hold the name still sends every load to the miss, which then re-checks only the dictionary.
- Call: `self` is not NULL, the callable is `record.function`, the record has an entry, and the
  call supplies `arity - k` words for some `k` within the record's defaults; the recursion limit
  admits it. Hit: the callable goes into the thread record's invocation word, the entry runs with
  `self`, the arguments and `k` retained defaults, the handoff and depth are restored, and the
  callable is released. Miss: `molt_call_loaded_method<N>`, unchanged.

Guard identities: the class layout version (bumped for the class and every subclass on any
mutation, HF-812) covers rebinding and MRO changes; `__class__` assignment changes the header
class word; an instance attribute creates the dictionary. A user write of a function's binding
metadata or code clears every record's entry for that function (`forget_method_site_call_plans`),
so its calls take the runtime, which reads the live defaults. A free-threaded runtime and an
isolate never fill a record: the record words are plain memory without a lock that orders their
writes with another runtime's reads. Runtime teardown empties every record and releases its edges.
Deleted with the site: `molt_load_method`, the thread-local method cache (`MethodIcEntry`,
`PinnedMethodIcEntry`, `method_ic_lookup`), and every by-bytes method name on the method path; the
zero-argument `super()` load keeps its runtime cache (`SuperIcEntry`). One runtime cache remains
on a site: a load the record cannot answer (a callable stored in an instance field, a descriptor)
takes the generic lookup, whose field tier (`field_sites`) is keyed by the record's address. It
goes when attribute sites land (stage 4, attributes).

**Implementation (constructor sites, HF-847, 2026-11-15).** A class call binds statically when
the frontend's class proof holds (`_class_constructor_refusal` returns None): the class statement
is at module top level and no code in the program rebinds its name (the HF-226 premise names every
writer), its namespace is closed, it has metaclass `type`, no decorator, no `__del__`, and
`__new__` resolves to `object.__new__`. The call site then needs positional arguments only, one per
`__init__` parameter after `self`, and an `__init__` that is a plain synchronous function whose
every return yields None (`MethodInfo.returns_none`; a valued return or `yield` keeps the runtime
call, which owns the `TypeError`). `C(args)` becomes `OBJECT_NEW_BOUND` and a direct `CALL` of the
compiled `__init__` with `self` as argument zero: no argument tuple, no bound method, no runtime
class call. A field-assignment body is still inlined. Arguments evaluate before the allocation, as
in CPython; an exception in `__init__` leaves through the call's exception edge, which releases the
allocation. Both are existing ops that every backend lowers, so the meaning is written once, in the
frontend. After a direct `__init__` call the result is declared `C` but not exact, since `__init__`
may assign `__class__`: field stores on it take the guarded form. Every class call that keeps the
runtime protocol records the failed fact in the build diagnostics, beside the closed-world binding
fallbacks (`closed_world_binding_fallbacks`; lines `module:line C(): runtime class call: reason`).

A class call with only positional arguments passes its operands directly even when it needs
the runtime class protocol. A statically identified class definition can nominate its ordinary
or generated initializer's code in `call_class_candidate`. The runtime checks the captured
class, runs `__new__`, then selects the initializer from the actual result type. It can use the
compiled entry if it matches that live callable. This edge carries the source call's argument
custody and the result's finalizer fact. Keyword and unpacked calls retain the argument builder.

The proof had not fired in real builds. The HF-226 source-demand analysis turned a store or load on
an instance (`p.x = i` in `main`) into a `protocol` demand on the constructor's result, which
escaped the class namespace and marked the class statement opaque, so `bench_struct`'s `Point`
was `definition_exposed`. An attribute access is descriptor-only: it runs the class's attribute
hooks and data descriptors and may release the old value. `_operand_dispatch_deferred` now gives an
escape-phase deferred reference the same phase as a source origin (`descriptor` plus `release`);
only a module reference still escapes. Analysis schema 67.

Measured (release, macOS arm64, `bench_struct` with its loop at 10,000,000, minimum of three
interleaved runs, output identical; base origin/main 1048061056, change on f1ce89791b, whose
runtime diff from the base is an async poll change and dead code):

| benchmark | backend | instructions retired |
|---|---|---|
| `bench_struct` x10 | LLVM | 162.21 G -> 43.07 G (-73.5%; 16,221 -> 4,307 per iteration) |
| `bench_struct` x10 | Cranelift | 164.79 G -> 44.05 G (-73.3%) |
| `bench_class_hierarchy` | LLVM, Cranelift | 16.44 G, 22.13 G: unchanged |
| `bench_method_defaults` | LLVM, Cranelift | 3.22 G, 4.31 G: unchanged |

The call sites in the hot loop of `main` (LLVM, `opt_explorer anatomy`) went from 20
(`molt_callargs_new`, two `molt_callargs_push_pos`, `molt_call_bind_ic_owned`, two
`molt_set_attr_object_ic`, seven exception tests, four releases, one retain, two polls) to 15
(`molt_object_new_bound`, `molt_object_field_set`, three `molt_guarded_field_set`, seven exception
tests, two releases, one poll). Compiled code rose from 1.4% to 2.0% of samples; field stores
(`guard_layout_match`, `object_field_set_ptr_raw`, field-storage resolution) and the allocation
(`pin_tuple`, `class_finish_definition`) hold the rest, which field access on exact receivers
removes next. Refused sites seen: `bench_class_hierarchy`'s `Leaf()` and `bench_method_defaults`'
`Obj()` stay opaque. The binding flow treats a method call on an instance (`obj.compute(i)`,
`o.m(total)`) as a call of an unknown callable, so the receiver escapes and the class statement
with it; the source demands do not yet bind the receiver to the method's `self` (see "Closed-world
properties" below for the protocol half of this, which is fixed). A call inside the class's own body or methods, a
class from another module, omitted defaults, keywords, a closure `__init__` (zero-argument
`super()`), dataclasses and `__slots__` keep the runtime call.

**Implementation (field slots, HF-847, 2026-11-15).** A field access the frontend proved (the
receiver's exact class, or a hoisted layout guard, and a stable layout: the `load`/`store` ops
at a fixed offset) has one meaning, `molt_codegen_abi::field_slot`, which Cranelift and LLVM
lower through their frame builders, as the list item sites do. The two hand-written backend
copies are deleted: LLVM's load called the runtime for every pointer value, Cranelift's load
always called it, and both stores inlined only an immediate into an object without `HAS_PTRS`.
The fast path admits a `TYPE_ID_OBJECT` receiver (its fields sit at the object address) whose
header lacks `HEADER_FLAG_HAS_INSTANCE_DICT`. A read returns the inline word, retained, unless
it is a `TYPE_ID_OBJECT` without an inline class (a superset of the missing word), which the
runtime resolves by name. A store ORs `HAS_PTRS` into the header (a relaxed atomic or) before
it stores a pointer, retains the new word, stores it, and releases the old word only when the
object already held pointers: until then every field is an immediate or the immortal missing
word. A non-pointer receiver (a failed allocation's sentinel, its exception pending) reads None
and stores nothing; a free-threaded build takes the runtime. The miss calls
`molt_object_field_get_ptr` / `molt_object_field_set_ptr`.

`HEADER_FLAG_HAS_INSTANCE_DICT` is sticky. The runtime sets it at the one place an instance
dictionary is published (`instance_set_dict_bits`); `HAS_PTRS` could not stand in, since any
pointer store sets it. All 32 header flag bits were taken, so the flag is the `TYPE_ID_OBJECT`
meaning of bit 22, which on a `TYPE_ID_TYPE` class means "declares `__del__`"; every reader of
either meaning tests the type id first, and both crates assert the pairing. The flag is in the
generated-object ABI facts (revision 14). A whole-program proof that no code can give a class's
instances a dictionary will delete the test (option A, later).

**Option A: closed field reads (design, 2026-11-30).** A proven read still pays four tests and
a miss path: a pointer receiver, `TYPE_ID_OBJECT`, no instance dictionary, and a slot that is
not the missing word. Because the miss can raise `AttributeError`, the read is an exception
source, and frame home placement must make every home current before it. On
`bench_descriptor_property` (LLVM 46.5 instructions per iteration, Cranelift 63.2, C 3.7) the
loop makes no runtime call, but about 8 instructions are the receiver tests and about 17 are
the exception check and the eager home and location stores the read forces
(`opt_explorer facts`: "write at BeforeOp(load_attr) runs every iteration"). Two whole-program
facts remove all of it. Both extend design 78's field facts (section 3.3) in the type-flow
authority; neither is a new analysis.

- **Closed layout, `ClassShape::Frozen` by proof (design 68, 3.2).** No code in the closed
  program can give an instance of exact class `C` a dictionary: every attribute store on a `C`
  instance is a fixed-offset store to a field of `C`'s layout, no named or computed store or
  delete can reach a `C` instance, and no `__dict__`, `vars()` or other reflection reaches one.
  Design 68's `Stable(g) -> Guarded` exists for programs that can change; a closed program that
  cannot is `Frozen` without `__slots__`.
- **Definite initialization of field `f` of `C`.** Every path through `C`'s resolved initializer
  stores `f` before it returns (a must-assign data flow over the initializer's TIR), and no
  delete of `f` reaches a `C` instance. A read on an instance the constructor returned then
  never finds the missing word.

A read with an exact receiver and both facts carries one proof. `field_slot` lowers it to the
inline load and its retain, with no receiver tests and no miss path, and its effects are
nothrow, so `check_exception_elim` drops its check and frame home placement keeps the homes
lazy. A read that lacks either fact keeps today's guarded site, and the build diagnostic names
the writer or path that refused it. Prevalence (CPython 3.12 Lib, AST count): 1,092 `@property`
definitions, 1,419 classes with `__init__`; instance field reads are the common case of
object-oriented code, which is why this precedes narrower cells (AGENTS.md census rule, HF-1024).

Implementation (2026-11-30; status 2026-12-13: not on main, and HF-1029 holds its code
shape). The frontend's whole-program demands record every name a plain
store writes on each class's instances (`PythonSourceDemands.instance_store_names`, carried on
`ResolvedInitializer.instance_stores`). Lowering stamps `exact_layout_closed` on the class
definition when each name is a layout field; the initializer row already refuses every other
writer (a computed name, `setattr`, a `__dict__` read or replacement, an escape to code the
analysis cannot follow). Type flow (`type_flow/fields.rs`) proves definite initialization with
a forward must-analysis over the resolved initializer: the offsets stored on `self` on every
path before it returns and before any other use of `self`, which freezes the set (code that use
runs may read any field). A delete of the field's name or offset anywhere refuses it. A read with
all facts carries `closed_field_proof`; effects read it as nothrow and callback-free, and the
walker selects `generate_closed_field_get` (`molt_codegen_abi::field_slot`) on Cranelift and
LLVM. The report (`MOLT_INLINE_STATS=1`) ends each `[field_facts]` line with `closed read` or
`guarded read: <reason>`. Differential: `tests/differential/basic/closed_field_reads.py`.
Open: an initializer that calls `super().__init__(...)` uses `self` first, so the base's
fields are not definitely stored for a subclass; a summary of a resolved base initializer's
definite stores, applied at that call, lifts it.

Deleted with the backend copies: the Cranelift store-mode projection (`TypedSlotStoreMode`,
`ScalarRepresentationPlan::typed_slot_store_modes`, the `molt_profile_struct_field_store` call
on compiled stores) and `emit_header_flags_load`. Measured (release, macOS arm64, instructions
retired, median of three interleaved runs, output identical, against origin/main d7550311dc):
`bench_struct` x10 LLVM 43.03 G -> 43.11 G (+0.18%), Cranelift 43.97 G -> 44.07 G (+0.23%);
`bench_descriptor_property` x10 unchanged on both. Neither benchmark has a hot proven site yet:
`bench_struct`'s loop keeps its three `molt_guarded_field_set` calls (on `self` in the inlined
`__init__` and on the declared-not-exact constructor result), and the one proven store it has
was already inline for an immediate. The small rise is the type-id test and the read of the old
word. The win arrives when the next slices make those guarded sites proven (exact construction
results under a no-`__class__`-writer fact, then exact `self`). Differential program:
`tests/differential/basic/class_field_slots.py`.

**Exact construction results (HF-847 step 2, slice b, 2026-11-15).** The HF-226 namespace-write
analysis now records every attribute store whose name it cannot read (`setattr(x, name, v)`,
`x.__setattr__(name, v)`, `object.__setattr__(x, name, v)`: `computed_member_store` rows) and the
literal-name `__setattr__`/`__delattr__` calls on receivers that are not modules. The graph joins
them into one program fact, `PythonNamespacePremise.instance_class_writer`: the first site that may
assign `__class__` on an instance (a named `__class__` store, a computed-name store, or a native
extension module), or None. With None, no code can change an instance's class, so the frontend
keeps a constructor's exact-class fact for the object's whole life: a direct `__init__` call no
longer demotes its result to declared, and a callback boundary keeps the facts of locals no
callback can rebind (function locals that are not global, nonlocal, free, cell, comprehension or
class-body bindings, and whose reads a frame proxy cannot have rebound). Such a fact is durable
(`ExactClassFact.durable`, `MoltValue.exact_class_durable`): it proves the class, which fixes
field offsets, and nothing else, because a callback may have stored an instance attribute that
shadows a class attribute or method. Only field access consumes it (`fields=True`); method
devirtualization and class-attribute binding keep the old token rule. Loop entry ends facts the
same way, since the loop's own assignments end their names' facts separately. With a writer, each
constructor site that keeps the guarded form names it in the build diagnostics
(`... result declared, not exact: __class__ may be assigned at module:line`).

Measured (release, macOS arm64, instructions retired, median of three interleaved runs, output
identical, against ada1e42de4): `bench_struct` x10 LLVM 43.03 G -> 30.39 G (-29.4%), Cranelift
43.98 G -> 31.74 G (-27.8%); `bench_descriptor_property` x10 unchanged (its read is a property).
The loop's three `molt_guarded_field_set` calls are gone on both backends: the inlined
`__init__`'s stores and `main`'s `p.x`/`p.y` stores are `field_slot` machine code. What remains
per iteration is `molt_object_new_bound` and the release of the previous `Point` (its terminal
free); the rest of the loop's call sites are cold paths. Differential program:
`tests/differential/basic/class_exact_results.py` (callbacks that create an instance dictionary
and shadow a method between accesses, `del` then read, a rebound local, subclasses).

**Closed-world properties (HF-847, 2026-11-15).** Two source-demand imprecisions marked a class
statement opaque (`definition_exposed`), which refused its constructor and every unguarded fact:

- `@property` was an unknown decorator: the call could run any code, so it exposed the class
  body's namespace and escaped the getter. `property(fget)` is now a retained wrapper like
  `classmethod` (`PythonElementProtocol.PROPERTY`; the source demands' `property_descriptor`
  candidate). It runs no code when built. An instance load of its name runs the property's
  `__get__`, which the class's instance hooks record as a `descriptor` demand on the property and
  the source demands turn into the getter's call; the load's value is the getter's return. A
  property is a data descriptor, so it is not a plain attribute for a native initializer's stores.
- A `protocol` demand on an instance (any operator on a value that may be one) escaped the
  instance's whole class namespace and the class object. A protocol finds its special method
  through `type(x)` and calls it, so it now escapes only the class family's members named in
  `IMPLICIT_INSTANCE_SPECIAL_METHODS` (CPython's slot table and special lookups, without
  `__init__`, `__new__`, `__init_subclass__` and `__class_getitem__`), runs the attribute hooks
  (the `descriptor` phase) and escapes values the class body exposed under no known name.

An exact receiver of a class whose layout no code mutates then reads a property without a layout
guard: a `property_field` getter (`return self._x`) is the field's `load`, and any other getter is a
direct `CALL` of the getter with the receiver. Analysis schema 68. Measured (release, macOS arm64,
instructions retired, median of three interleaved runs, output identical, against 735e607c11):
`bench_descriptor_property` x10 LLVM 30.36 G -> 0.44 G (-98.6%; 6,073 -> 88 per iteration),
Cranelift 31.12 G -> 0.85 G (-97.3%); `bench_struct`, `bench_class_hierarchy` and
`bench_method_defaults` unchanged on both. The loop of `main` (LLVM, `opt_explorer anatomy`) went
from `molt_get_attr_object_ic` and the slow arms of `+=` and `<` to an inline field read; its
remaining runtime calls (`molt_object_field_get_ptr`, `molt_operator_iadd`, `molt_operator_lt`)
are cold arms. Differential program: `tests/differential/basic/class_property_closed_world.py`.

**Implementation (object lifecycle, HF-202, design 2026-11-20).** Measured on main 24beaf227a
(release native, macOS arm64): `value = object(); hits += type(value) is object` retires about
2,200 instructions per iteration against 89 for the empty loop. C pays 20-50 for a `malloc`, a
header store and a `free`. Compiled code already inlines the count decrement
(`inline_refcount`); the cost is the runtime's terminal release (`molt_dec_ref_obj` 42.6% of
samples) and its generic allocation (`molt_object_new` 28.5%). The release re-derives on every free
what the class decided once: `object_has_finalizer` walks the MRO, the terminal body opens the
bounded-release frame, classifies the retirement and looks up the field layout. The allocation
re-validates the class (`class_finish_definition`, shape, layout size, native prefix, field table,
class-edge admission) on every call. A bare `object()` is GC-tracked, which CPython never does.

The design moves each per-class decision to the class, keeps it current through the one class
mutation authority, and lets the runtime and compiled code act on it with plain loads.

*1. The class lifecycle plan.* A new scalar class payload word, `CLASS_LIFECYCLE_PLAN_WORD`
(after the native-next word; the two conditional reference slots move up one), holds a typed
`ClassLifecyclePlan` (`object/lifecycle_plan.rs`): flags `FINALIZER` (some MRO member declares
`__del__`), `PLAIN` (instances are `TYPE_ID_OBJECT` with shape `Plain`, no native prefix, no
intrinsic layout owner, fields contiguous from offset 0, a dictionary word at the tail),
`UNTRACKED` (instances are never GC members: exact `object` only), `INLINE_ALLOC` (`PLAIN`, sealed,
not abstract, small size class), `NATIVE_NEW` (the class ends in a native constructor other
than `object`'s, so `object.__new__` refuses the class while that constructor still allocates from
the plan). The class word `constructor` (`ClassConstructor`, CPython's `tp_new`) decides it: class
creation and each write or delete of `__new__` set that word, and `type.__call__` and the safety
check of a native `__new__` read it. The plan also holds the
size class and the field word count. The word is
computed at the end of `class_finish_definition` and recomputed for the class and every descendant
inside `class_bump_layout_version`, the HF-812 authority every class mutation already calls (a
`__del__` store refreshes the declaration flag before its `TypeMutation` publishes the bump; a
`__bases__` store bumps after it rebases). A zero word means "no plan": every reader takes the
generic path, so a class that is not sealed is never misread. `object_has_finalizer` reads the
`FINALIZER` bit for a class-bearing instance; debug builds compare the word with a fresh
computation at each read (the oracle). Generators keep their own finalizer query.

*2. GC admission follows CPython exactly.* CPython links every instance of a heap class into
generation 0 at allocation (`type_new_alloc` sets `Py_TPFLAGS_HAVE_GC` on every heap type;
`gc.is_tracked(C())`, `C` with `__slots__ = ()` or `('x',)`, is True on 3.12.16 and 3.14) and never
tracks an exact `object()`. So an instance of a user class stays a member from allocation, and its
allocation counts toward generation 0, as now; lazy admission on the first reference store would
change `gc.is_tracked`, `gc.get_objects()` and the collection schedule. An exact `object()` takes
no GC head, no membership and no count: it cannot hold a reference (no dictionary, no slots, no
`__class__` assignment). The brief's outcome 2 ("admitted when it first publishes a reference")
holds for exact dicts and tuples only; instances keep CPython's rule.

*3. Runtime terminal fast path.* `dec_ref_ptr_terminal` frees in place, before the bounded-release
frame, when the snapshot proves nothing can observe the death: `TYPE_ID_OBJECT`, aux kind
`CLASS_INLINE` with an owned class edge, none of `HAS_WEAKREF`, `HAS_ABI_VIEW`, `SPAWN_RETAIN`,
`SCOPED` or `HAS_PTRS` (field-slot invariant 4: while clear, every field holds an immediate or the
immortal missing word and there is no dictionary), and a class plan with `PLAIN` and without
`FINALIZER`. Such a release runs no Python code, releases no child and so cannot nest; it is
equivalent to entering the frame and running the body, provided the frame would not defer it
(no active release, or depth below `RELEASE_DEPTH_LIMIT` and, on a 3.12 target, trashcan nesting
below 50). It untracks (when accounted), detaches the class edge, frees, accounts and releases the
class. A plain instance that holds pointers keeps the bounded frame, but its field release reads
the plan's field count (one loop over contiguous words and the tail dictionary word) instead of
the field-layout closure and the dictionary-pointer dispatch.

*4. Runtime allocation fast path.* `molt_object_new` and `molt_object_new_bound` read the class
plan. With `INLINE_ALLOC` they allocate the size class plus the class word and, unless
`UNTRACKED`, a GC head.
They store the header, fill the fields with the missing singleton, retain the class into the
inline lane, admit the GC member and publish. The plan exists only for a
sealed class, and a mutation that could invalidate it rewrites it first. Without it they take the
current path, which keeps every error.

*5. Compiled code, one generator.* `molt_codegen_abi::object_lifecycle` owns the meaning; the
shared walker lowers it on every backend through its frame builder, as `field_slot` and
`list_item` do. No backend holds a copy.
- Allocation (`ObjectNew`, and `ObjectNewBound` whose class operand is a proven class): load the
  class plan word; if `INLINE_ALLOC` and the thread record's lifecycle-hooks word is zero (no
  resource limit installed, no profile counters), call the allocator entry
  (`molt_heap_alloc_zeroed(bytes)`: `mi_zalloc_small` on native, the target allocator on WASM; a C
  program pays the same call), store the header words (type id and count 1 as one 64-bit store;
  flags, size class and aux kind as one), fill the fields with the missing singleton, retain the
  class into the prefix word, and, unless `UNTRACKED`, push the member and count the
  allocation through the GC record the thread record lends (step 6). A null result, a set hooks
  word, a missing plan bit or a full member vector takes `molt_object_new_bound`.
- Release: the existing `generate_refcount` release keeps its window. On the cold side, a count of
  1 on an object whose header snapshot matches the terminal fast path of step 3, whose class plan
  is `PLAIN` without `FINALIZER`, with the hooks word zero and no terminal release active on the
  thread, frees inline: untrack through the GC record, store nothing else, call
  `molt_heap_free(object)`, release the class inline. Everything else calls `molt_dec_ref_obj`.
- `type(x)` where the frontend proved `x`'s exact class durable: read and retain the class through
  the inline aux word, or use the class constant when the class is a proven global.

*6. The GC record.* Inline tracking needs the runtime's generation-0 member vector, ordinal counter
and count words at fixed offsets. `GcRuntimeState` exposes them through one `#[repr(C)]` record
whose address the thread record lends (as it lends the recursion-limit pointer). Track: if the
vector has room, store `(object, ordinal)` at its end, write the head word, bump the length, the
ordinal and count 0, and take the runtime's `schedule_if_due` only when count 0 passes threshold
0. Untrack: read the head, swap-remove, rewrite the moved member's head, decrement count 0, and go
cold when a retirement watch is armed. The runtime's `Membership` keeps the same layout, so the
two cannot drift; the runtime's tests drive both through the shared test machine.

Each runtime instance owns its own GC record, and the thread record of every thread attached to
that runtime lends that record, so an isolate (every threaded program runs its threads as
isolates) keeps the inline path with its own members, as its objects already are members of its
own state.

*7. Closed world first (section 4.5a).* Where the frontend proves a class sealed (no code in the
program writes its `__del__`, `__bases__` or `__class__`, or a base's, and it binds no native
extension), its plan is a compile-time constant: a proven `C()` emits the inline path with the plan
bits as constants, no plan-word load and no plan test, only the hooks-word check. The plan-word load
is the guarded form for a class the program can still mutate, and its build diagnostic names the
writer (`module:line C(): lifecycle plan guarded: __del__ may be assigned at module:line`).

*8. Pointer fields.* A `PLAIN` class without `FINALIZER` knows its field word count, so a release
of an instance that holds pointers is an inline loop: apply the `generate_refcount` release to each
field word and to the tail dictionary word, then free. It calls the runtime only when a child
reaches zero (the child's own release decides its path) or when the bounded-release depth would
defer the child; the runtime terminal fast path of step 3 does the same for runtime releases,
inside the bounded frame, so nesting stays bounded.

Correctness rules: `__del__` timing and order, resurrection and weakref callbacks are untouched,
because every fast path requires no finalizer in the MRO and no weakref; `gc` counts, membership,
`get_objects()` and `is_tracked` are CPython's (step 2); a 3.12 trashcan deposit is never skipped
(step 3); a free-threaded build takes the runtime (no inline record). Oracles: the
existing finalizer-declaration, weakref, bounded-release and GC tests; new differential programs
for `__del__` added and removed on a base after instances exist, `__bases__` reassignment,
resurrection, weakref callbacks on instances, `gc.is_tracked`/`gc.get_count` around `object()`
and user instances, and deep release chains.

Slices, each measured on the probe and the three benchmarks (LLVM and Cranelift) and landed alone:
S1 plan word, plan-keyed finalizer query, terminal fast path and an untracked `object()`; S2 plan
allocation in the runtime; S3 `object_lifecycle` allocation and free for `UNTRACKED` classes plus
the hooks word; S4 the GC record and inline tracking, which makes a user class `C()` call-free,
with closed-world constant plans (step 7) in S3 and S4; S5 `type(x)` as a header load; S6 the
pointer-field release (step 8), measured on `bench_struct` and `bench_object_class_lifecycle`.
Native is validated on LLVM and Cranelift; the frozen WASM backend gets the generator through the
shared walker when WASM moves to LLVM wasm32.

S1 landed (2026-11-20): the plan word, the plan-keyed finalizer query, the terminal fast path and
an untracked `object()`. Measured (release, macOS arm64, instructions retired, median of three
interleaved runs against d02c85cff4, output identical):

| program | LLVM | Cranelift |
|---|---|---|
| `object()` probe, 1M | 2.26 G -> 1.44 G (-36.5%; 2,193 -> 1,367 per iteration) | 2.30 G -> 1.48 G (-35.8%) |
| `Point(i, 1)` probe, 1M | 3.03 G -> 1.84 G (-39.2%) | 3.11 G -> 1.95 G (-37.3%) |
| `bench_struct` | 3.02 G -> 1.83 G (-39.3%) | 3.08 G -> 1.92 G (-37.7%) |
| `bench_object_class_lifecycle` | 10.65 G -> 9.07 G (-14.8%) | 10.73 G -> 9.19 G (-14.4%) |
| `bench_gc_pressure` | 8.42 G -> 8.40 G (noise) | 8.42 G -> 8.45 G (noise) |

`bench_object_class_lifecycle` moves least: its `Plain()` loop (`__slots__ = ()`) still
constructs through the runtime class call. What remains of the `object()` iteration is the
generic allocation (S2), the two runtime entries for allocation and release (S3) and `type(x)`
(S5). Differential program: `tests/differential/basic/object_lifecycle_plan.py`.

S2 landed (2026-11-20): the plan also carries `INLINE_ALLOC` (plain, not abstract, not a poll
adapter, a small size class) and the size class. `object()`, `object.__new__(C)` and the class
allocation behind a proven `C()` then allocate from the plan alone (`alloc_planned_instance`): one
allocator call with no zeroing pass, the header, the missing word in each field, the class edge
and, for a heap class, GC admission, with no class re-validation, no field-table walk and no
class-edge admission. Measured (release, macOS arm64, instructions retired, median of three
interleaved runs against 5971a85b67, output identical):

| program | LLVM | Cranelift |
|---|---|---|
| `object()` probe, 1M | 1.46 G -> 1.17 G (-19.8%; 1,367 -> 1,095 per iteration) | 1.51 G -> 1.21 G (-19.4%) |
| `Point(i, 1)` probe, 1M | 1.87 G -> 0.86 G (-53.9%) | 1.98 G -> 0.97 G (-51.0%) |
| `bench_struct` | 1.86 G -> 0.85 G (-54.2%) | 1.95 G -> 0.93 G (-52.3%) |
| `bench_object_class_lifecycle` | 9.10 G -> 8.09 G (-11.0%) | 9.22 G -> 8.21 G (-10.9%) |
| `bench_gc_pressure` | noise | noise |

What remains of the `object()` iteration (sampled, LLVM): `type(value)` (`molt_type_of`,
`real_type_bits`) and the `object` load (`molt_builtin_type`) about a third, the generic `+=` of a
bool about a fifth, and the runtime entries for allocation and release; S3 and S5 own them.

S3 and S4 landed together (2026-11-21): compiled code allocates and frees a plain instance inline
through `molt_codegen_abi::object_lifecycle`, which the shared walker lowers on Cranelift and LLVM
(`SiteBody::ObjectAlloc`; LLVM places it in an always-inlined body, Cranelift inline).
- Allocation (`object()` and a proven `C()`): the plan word (for `object()` the constant
  `ROOT_OBJECT_PLAN`, since the builtin class is immutable and the runtime asserts the constant when
  it seals), one call of the allocator entry `molt_heap_alloc` (mimalloc, with the resource
  tracker's charge), the header words of `planned_header_words` (the runtime's own planned
  allocation writes the same words, checked in debug builds), the missing word in each field, the
  class retain and, for a heap class, generation-0 admission through the GC record. The size-class
  table moved to `molt-codegen-abi`, its one home.
- The GC record (step 6) is the head of `GcRuntimeState`, now `#[repr(C)]`: the thresholds, the
  counts and the membership, whose member lists are fixed-layout vectors (`MemberList`) with the
  ordinal counter and a watch word after them. Each runtime's binding lends its own record through
  the thread record (`THREAD_RECORD_GC_RECORD_OFFSET`), so isolates keep the inline path; a
  free-threaded binding lends none, and neither does a target whose pointers are not 64 bits (the
  record's layout is the 64-bit one), so wasm32 tracks through the runtime. Admission takes the runtime when generation 0 has no room, when
  count 0 reaches threshold 0 (the runtime schedules the collection) or when a retirement watch is
  armed.
- Release: every release refcount site's slow call reaches the program's one terminal-release
  helper (`molt_release_terminal`, a walker helper body on Cranelift, a `noinline` body on LLVM).
  The slow call carries every release the site does not decide inline: a count of 1, but also
  runtime admission and a hardened or atomic build. So the helper first requires plain storage, the
  invocation's plain admission and a count of exactly 1. It then frees a plain instance that nothing
  observes: no weak reference, C view, scheduler retain, scoped storage, pointer field or
  finalizer, no terminal release active on the thread (`THREAD_RECORD_TERMINAL_RELEASE_OFFSET`) and no profile counters. A GC member leaves its
  list as the runtime's untrack does, and `molt_heap_free` returns the storage. Everything else calls
  `molt_dec_ref_obj`.

Measured (release, macOS arm64, instructions retired, median of three interleaved runs against S2,
output identical):

| program | LLVM | Cranelift |
|---|---|---|
| `object()` probe, 1M | 1.15 G -> 0.89 G (-23.1%; 1,079 -> 813 per iteration) | 1.19 G -> 0.95 G (-20.4%) |
| `Point(i, 1)` probe, 1M | 0.84 G -> 0.51 G (-39.1%) | 0.95 G -> 0.66 G (-30.2%) |
| `bench_struct` | 0.83 G -> 0.50 G (-39.2%) | 0.91 G -> 0.62 G (-31.3%) |
| `bench_object_class_lifecycle` | 8.08 G -> 7.80 G (-3.5%) | 8.19 G -> 7.93 G (-3.2%) |
| `bench_gc_pressure` | 8.54 G -> 8.59 G (+0.6%, the noise band) | 8.51 G -> 8.60 G (+1.1%) |

A release that reaches the helper but not the inline free (a list, a string, an instance holding a
pointer) pays one extra call before `molt_dec_ref_obj`: `bench_gc_pressure`, which frees dicts and
lists, rises 0.6% on LLVM (inside the noise band) and 1.1% on Cranelift.
`bench_object_class_lifecycle` moves little because its `Plain()` (`__slots__ = ()`) still
constructs through the runtime class call.

S4b and S5 (2026-11-21):
- Proven plans (step 7). The class model derives each class's instance plan from its sealed layout
  (`class_model.release_plan`: fields as contiguous words from offset 0, then the dictionary word,
  no metaclass). A proven `C()` carries the field word count (`OpIR::release_plan`, TIR attribute
  `release_plan`), and its allocation compiles in the plan word of the one formula,
  `object_lifecycle::plain_instance_plan`, which the runtime also publishes at seal. No plan load,
  no type test, no plan test. The layout fixes everything allocation reads when the class is
  created; a later `__del__` changes only the finalizer bit, which allocation never reads and the
  release reads from the class at run time, so a missed writer cannot make the constant wrong. A
  layout that proves no plan keeps the guarded load and names why in the constructor diagnostics
  ("guarded allocation: ...").
- `type(x)` (S5) is `object_lifecycle::generate_type_of`: the inline class word of a non-native
  object whose word names a class, retained; anything else calls `molt_type_of`. The builtin
  `object` reference (`BUILTIN_TYPE` with the `object` tag) is the thread record's `ObjectClass`
  word (`generate_builtin_type`); other tags call `molt_builtin_type`.

Measured (release, macOS arm64, instructions retired, the lowest of three interleaved runs against
S4, since the first runs of fresh binaries paid a launch scan of up to 25 M; output identical):

| program | LLVM | Cranelift |
|---|---|---|
| `object()` probe, 1M | 884 M -> 634 M (-28.3%; 810 -> 562 per iteration) | 948 M -> 727 M (-23.3%) |
| `Point(i, 1)` probe, 1M | 510 M -> 450 M (-11.9%) | 663 M -> 634 M (-4.5%) |
| `bench_struct` | 503 M -> 435 M (-13.5%) | 627 M -> 599 M (-4.4%) |
| `bench_object_class_lifecycle` | 7.79 G -> 7.37 G (-5.3%) | 7.93 G -> 7.59 G (-4.3%) |
| `bench_gc_pressure` | 8.58 G -> 8.58 G (0.0%) | 8.63 G -> 8.63 G (-0.1%) |

These numbers include the terminal free's count and admission test (one load and two compares).

What remains of the `object()` iteration (LLVM disassembly): the generic `range` iteration and `+=`
(`molt_operator_index`, `molt_operator_lt`, `molt_operator_iadd`, `molt_add`) on untyped
operands, and the allocator call. Neither lifecycle entry runs on the hot path.

S6 (2026-11-21): the terminal release also frees a plain instance whose fields hold references
(`HAS_PTRS`), when nothing else can observe the death. Each field's reference drops in field
order before the free, as CPython's `subtype_dealloc` clears slots: a count that stays positive
falls inline, and a last reference (or one in runtime custody) is `molt_dec_ref_obj`'s, so the
runtime bounds nested frees and compiled code never recurses. The loop
(`object_lifecycle::generate_release_fields`) runs out of line in one `noinline` field-release
helper per module, so an instance without references pays one flag test. An instance that ever had
a dictionary still takes the runtime: the runtime sets `HAS_INSTANCE_DICT` when it publishes one
and never clears it. New probe: `Pair(name, tag)` holding a shared string and list, 1M iterations.
Measured (release, macOS arm64, instructions retired, the lowest of three interleaved runs against
a08e3e4de6, output identical):

| program | LLVM | Cranelift |
|---|---|---|
| `Pair(name, tag)` probe, 1M | 2.13 G -> 0.70 G (-67.3%; 2,063 -> 626 per iteration) | 2.31 G -> 0.92 G (-60.2%) |
| `Point(i, 1)` probe, 1M | 449 M -> 451 M (+0.5%) | 633 M -> 637 M (+0.6%) |
| `bench_struct` | 435 M -> 437 M (+0.7%) | 599 M -> 604 M (+0.7%) |
| `bench_object_class_lifecycle` | 7.38 G -> 7.38 G (0.0%) | 7.59 G -> 7.59 G (+0.1%) |
| `bench_gc_pressure` | 8.56 G -> 8.59 G (+0.4%, noise) | 8.59 G -> 8.63 G (+0.5%, noise) |

An instance without references pays about three instructions per free: the flag test and the
saved registers of a helper with one more call. Inline, the loop cost twice that (register
pressure and hoisted constants in the hot helper), which is why it moved out of line.

S7 (2026-11-21): a class declaring a literal empty `__slots__` (`()` or `[]`) on `object` alone, whose
methods store no attribute, has the static empty layout (no slot; its words are the runtime's
dictionary word alone), so a proven `Plain()` constructs inline instead of through the runtime
class call. Any other `__slots__` keeps the runtime's slot layout. Measured on a `Plain()` loop
without an identity test (release, macOS arm64, instructions retired, lowest of three interleaved
runs, output identical): LLVM 6.53 G -> 0.37 G (-94.4%; 6,454 -> 296 per iteration), Cranelift
6.59 G -> 0.45 G (-93.2%). `bench_object_class_lifecycle` does not move yet: its `type(value) is
Plain` test exposes the class to the whole-program analysis (HF-971), so the class call stays.

Rejected: lazy instance admission (diverges from CPython, step 2); a
per-release MRO walk or version-validated cache (the bump already visits every affected class);
inlining mimalloc's thread-local page pop (couples compiled code to allocator internals for about
five instructions over the call).

**Invariant J3.** A site's cache record is the only cache for that site, and its guard compares
identities that the runtime bumps on every mutation that could change the result (class version,
module slot write, builtins version). Check: mutation tests per guard kind (rebind a global, add a
data descriptor to a class, assign `__class__`) run on native, LLVM and WASM and must observe the
new value at the next execution of the site.

### 4.5a Closed world: prove the fact, then emit the operation (2026-11-13)

Molt compiles the whole program, the standard library included. The verified subset excludes
`eval`/`exec` and runtime monkeypatching (spec 0216). A fact that no code in the program can
change at run time is therefore a compile-time constant. GraalVM Native Image, Codon and mypyc bind
on such facts. HotSpot and V8 cannot, because new code can arrive at run time, so they guard and
cache. Sections 4.5 and stage 4 borrowed the JIT answer. This section replaces it as the default.

**Rule.** A proven site emits the operation itself: an instruction, a field load at a fixed offset,
or a direct call of a compiled function. It makes no runtime call to find, check or bind the
operation. The only runtime call left on a proven site is a direct call to an intrinsic that has
no TIR primitive. A guard, a site record or an inline cache exists only where the program contains
a possible writer. The build diagnostic for that site names the writer (`module:line`, construct)
or the analysis limit (computed name, escaping `globals()`, import cycle). An unproven site keeps
the generic path. A guarded middle tier needs a measured class of hot unproven sites first.

The owner's correction that set this rule: the approved 2026-11-13 design for `math.sqrt` checked
the receiver with a runtime slot base and compared the callee with a published object on every
call. That was three cheaper runtime calls in place of one expensive path. The design was
replaced before implementation.

**One whole-program fact pass at integration.** Integration sees every module's lowered ops, the
import graph and the namespace facts. Each fact below has one authority, and each consumer reads
it:

| fact | authority | consumers |
|---|---|---|
| Writers: module attributes, module globals, class attributes, `__class__` | HF-226 namespace writes (`python_namespace_writes`, `python_namespace_graph`, `verified_namespace_premises.md`); extend for classes | static module-attribute binding; module globals as static cells; devirtualized methods; fixed field offsets |
| Import redirection: `sys.modules` keys, hooks, `__import__`, module specs | `ImportRedirects` (`python_import_redirects`, bedrock §13 D1/D2b); `closed_writers(row)` empty is `MODULE_FLAG_FIXED` | `import M` of a Fixed row is one acquire load of its ready word, a zero test and a retain (`ModuleImportClosed`, landed 2026-11-16); static cells (C4) and F3 read `redirect` |
| Class hierarchy: classes, subclasses, per-class mutation | new; preorder numbering of the class tree | `isinstance` and `except C` as a class-id range check; method devirtualization; inline construction |
| Reachability: functions, intrinsics, stdlib modules | new; replaces the intrinsic registry's keep-alive roots | compile and link only reachable code |
| Build-time initializability: pure module initializers | new | run the initializer at build time and serialize its heap into the binary (GraalVM image heap) |

Measured stakes (release, macOS arm64; profiles and per-op counts from 2026-11-12 and 2026-11-13):

| consumer | today | stake |
|---|---|---|
| `math.sqrt(x)` and other module functions | by-name attribute lookup, then the generic call | attribute access 27.2% and call dispatch 28.7% of `bench_math_numeric` samples; compiled code is 2.5% |
| module globals (`total`, `index`) | static cells for cell-eligible modules (landed 2026-11-13); slot table inside the module dictionary, `molt_global_slot_set` per store, elsewhere | was 38% of LLVM self samples in `bench_method_defaults` after method sites |
| methods with a proven receiver class | class-version guard and site record per call | the guard and record remain after the -56% to -81% method-site win |
| `isinstance`, type dispatch | runtime MRO walk | 4,702 against 795 instructions (5.9x CPython); type dispatch 7,678 against 1,031 (7.4x) |
| `except C` | runtime class match | `raise_user` 7.9x CPython |
| construction | generic `__new__`/`__init__` | 4.7x to 11.3x CPython |
| startup | runtime initialization of `sys`, builtins and stdlib modules | about 98 million instructions; C 12.0 million, Rust 15.4 million |
| binary size, build time | every stdlib function and intrinsic stays alive | 804 stdlib functions compiled for a five-line program; 59 MB debug and 11.6 MB release binaries |

**Measure against native code.** Report runtime calls per iteration in the emitted IR, the
compiled-code share of profile samples, and instructions retired against C, Rust or Go versions of
the program. CPython is the correctness oracle. It is not the performance bar.

**First consumer (lane module-attr-call-sites, landed 2026-11-13).** `m.f(args)` binds
statically when four facts hold. F1: no writer of `f` in `M`'s namespace in any module: `f` is in
neither `M`'s own deferred writes (`PythonNamespaceSummary.own_names`, carried on the scan
authority) nor the premise's foreign writes; an unknown set proves nothing. F2: `M`'s body stores
`f` once, unconditionally (depth 0 of a body chunk that its init calls exactly once,
unconditionally), from its intrinsic publication, and never deletes it. F3: the receiver is a global
of `U` bound only by `import M`, stable in `U`, with a canonical import (no reached `sys.modules`,
import-hook or `__import__` writer), and `U` is not reachable from `M`. F4: positional arguments
match the intrinsic's arity, and the intrinsic is in `PUBLIC_DIRECT_CALL_BINDINGS` (generated by
`tools/gen_intrinsics.py`; a runtime test fails if a member declares a call signature).
Integration (`molt.cli.closed_world_bindings`) deletes the attribute read and makes the call a
direct call of the intrinsic; the receiver's global read stays, so a read before the import still
raises `NameError`. The frontend attaches its guess of `M` only to import-bound receivers;
integration consumes it on every lane. A qualifying site that fails keeps its generic call, and the
build diagnostics (`closed_world_binding_fallbacks`) name the failed fact and the attribute writers.
To make F1 hold under `typing`, the namespace-write authority follows a foreign namespace mapping
that escapes into a local or a call argument through per-function write summaries, to a fixed point:
a name is written when it is item-written, has a non-read method called on it, is declared
`global`/`nonlocal`, is captured by a nested scope that does not rebind it, or reaches a written
parameter; a callee resolves only to an undecorated `def` the module binds once; a call of the
builtin `eval`/`exec` does not write (spec 0216). Measured on `bench_math_numeric` at 20 times its
size, interleaved against the base, output identical: LLVM 119.0 G → 12.46 G instructions retired
(-89.5%), 3.8 s → 0.35 s user; Cranelift 124.3 G → 16.34 G (-86.9%), 4.0 s → 0.45 s. Compiled code
rose from 2.5% to 20.5% of samples; the module-global stores (54%) are the next consumer, and the
late-TIR float `sqrt` (about 15%) waits for the shared lowering (HF-843).

A dynamic entry's caller can take the whole namespace, including when it
executes the same initializer in a fresh module. Discovery marks each explicit
root as reflected by module ID (HF-956). Its globals stay in the dictionary.
Ordinary imports retain their own proof until a reached capability can
also execute them privately. The execution target can be a runtime path
or a loader's module object. Without a bound target, every admitted body
can run against another globals mapping and cannot own static cells.

**Second consumer: module globals as static cells (lane static-module-cells, 2026-11-13).** A
module is cell-eligible when no code reaches its namespace mapping by identity and every writer is
named (`molt.cli.static_module_cells`, facts C1-C6): its own code calls no `globals()`,
module-scope `vars()`/`locals()` or `exec`/`eval`; no activated code reaches `M.__dict__`,
`vars(M)`, a `sys.modules` entry's `__dict__`, a `__globals__` or an `f_globals` except by literal
dunder keys (the HF-226 authority's `reflection` rows, `verified_namespace_premises.md`); no
activated code reads a code object that `FunctionType` could run over another globals mapping
(the premise's `code_rebinding`, added 2026-11-14 after static cells read the defining module's
cells under foreign globals); its own
deferred writes and its foreign writes are named sets; its body does not star-import; no writer
redirects its import (the per-row `ImportRedirects` fact, import bedrock §13: a `sys.modules` write
of the module or an ancestor, a hook or `__import__` write); no handler can swallow a failure of its
body (a guarded import of it or of a transitive importer, which would re-run the body over the
first run's cells; HF-877, 2026-11-16); and the program loads no extension module
and spawns no isolate thread. The entry module also must not be imported by its own name. Each
name of an eligible module's layout is then one word of a writable block in program data, defined
once in the program object (`__molt_static_cells_<module>`; a WASM mutable data segment) and
initially unbound. Compiled reads keep `GlobalSlotGet` over the block's base, a link-time
constant (`StaticCellBase`): load, unbound test, retain, cold by-name read. A store is
`StaticCellSet`, one `molt_codegen_abi::static_cell` generator every backend selects: retain the
new value, swap it in (atomically in a free-threaded build), release the old word. No runtime
call, no slot table, no dictionary mirror. The base travels shifted right by 3, so a block must
stay 8-aligned: WASM relocatable output now declares every data segment's alignment in the
linking section (`WASM_SEGMENT_INFO`); without it `wasm-ld` placed segments 1-aligned. The module's init binds the block to its new module
object (`molt_static_cells_bind`, once per module), and the dictionary never holds a layout name:
attribute reads (the generic instance-dictionary tier), `setattr`, `del`, global lookup by name,
`dir`, star import and shutdown retirement consult the cells through the registry's sorted
layout. Computed-name reads (`getattr(m, name)`, `hasattr`, pickle's `find_class`) therefore keep
a module eligible. The bind also records the builtin binding guard bits (HF-79) of every layout
name some code may store, since a cell store never reaches the dictionary's guard state. Every
layout name whose body store is unconditional, once, at initialization, with no other writer,
carries an `InitOnce` fact (function, class, module, intrinsic or other) in the build diagnostics
(`static_module_cells`); the third consumer below reads it. An ineligible module keeps its
dictionary and slot tables unchanged, and the diagnostics name the failed fact.

Measured at 20 times `bench_math_numeric`'s size and on `bench_method_defaults`, interleaved
against the base (origin/main 1147b68524), release, macOS arm64, output identical:

| benchmark | backend | instructions retired | user time |
|---|---|---|---|
| `bench_math_numeric` | LLVM | 12.48 G → 4.73 G (-62.1%) | 0.36 s → 0.14 s |
| `bench_math_numeric` | Cranelift | 16.35 G → 9.12 G (-44.2%) | 0.55 s → 0.29 s |
| `bench_method_defaults` | LLVM | 5.06 G → 2.51 G (-50.5%) | 0.14 s → 0.07 s |
| `bench_method_defaults` | Cranelift | 6.99 G → 4.68 G (-33.0%) | 0.23 s → 0.16 s |

The loop's stores of `total` and `index` make no runtime call: `molt_global_slot_set`,
`dict_replace_value` and the dictionary reference drop are gone from the profile, and compiled code
rose from 20.5% to 55% of non-startup samples on LLVM (65% on Cranelift; `sample`, 200 times the
original size). The math intrinsic bodies hold most of the rest (HF-843). What remains on a read
is the load, the unbound test (compare and branch against a materialized constant) and the retain:
a float or inline-int read adds about 3 instructions of tag test, and a pointer read (the `math`
receiver, which the closed-world binding keeps for its `NameError`) about 15 for the inline
retain and 15 more for the release that follows, about 140 of the loop's 770 instructions per
iteration. `InitOnce` with proven initialization dominance removes both (HF-846). A proven foreign
`M.x` read whose cell has an `InitOnce` fact is a cell load too, and a call through it enters its
target directly (HF-845, 2026-11-16: a loop of 3M cross-module calls, LLVM, 7.35 G → 1.33 G
instructions). Not yet compiled: foreign `M.x` stores and `del` (one runtime call routed to the
cell, HF-845).

HF-844 (2026-11-14): 175 stdlib modules end with `globals().pop("_require_intrinsic", None)`,
which counted as reaching the module's own mapping. At module scope, with its value discarded, a
literal key and a constant default, that statement equals a `del` that tolerates an unbound name.
The frontend lowers it to `module_del_global_if_present`, and the HF-226 authority classifies the
same statements through the same predicate (`own_namespace_literal_delete`); a module that binds
`globals` in any scope keeps the old reach. `os`, `_abc` and `typing` replaced computed-key loops and a `globals()`
cache with literal pops and a `global` declaration. `bench_math_numeric`'s 27-module
closure went from 8 to 17 cell-eligible modules (`math`, `abc`, `copyreg`, `typing`, `os`,
`_collections_abc`, `importlib`, `zipimport` among them; 18 with `_abc`). `__future__` still
writes its own namespace by a computed key.
Retired 2026-12-13: the admission was one syntactic shape, and the Rust emitter did not lower
it, so a cell module's real `dict.pop` missed the cell. Both spellings are deleted. 174 stdlib
glue modules with the statement reach their own mapping again and lose static cells until the
namespace effect table (HF-1189) proves the delete.
HF-1189 (2026-12-17) proves it: the own-namespace effect table admits the statement when the
program proves `globals` is the builtin, and both initializer emitters lower the admitted list
(`docs/design/verified_namespace_premises.md`, "Own-namespace effect table").

**What the swallower rule protects, and the facts that would narrow it (design, 2026-12-17).**
The rule protects one event: a body that fails, a handler that swallows the failure, and a later
import that runs the body again over the cells the first run already wrote. The event needs the
module absent from `sys.modules` when the second import starts. A module that is fully initialized
before a swallowing site can first run is a `sys.modules` hit at that site, and the site cannot
re-run it. Measured on the with-argparse program at the HF-1189 tip: 50 of 53 modules lose cells;
44 lose them only to this rule. All 44 cite the computed `__import__` in
`encodings.search_function` (line 100, under `except ImportError`); 2 also cite `import pwd` in
`os.path.expanduser` (`os:713`). Two facts free disjoint sets:
- **Prefix fact.** The key at `encodings:100` is `"encodings." + name`. Its reach is the import
  closure of the `encodings` package, not every module. The rule ignores the prefix today, so it
  taints the entry module and `argparse`. With every import at any depth of all 52 `encodings`
  submodules plus `pwd` as an over-approximation, 13 of the 44 fall outside that closure
  (`_frozen_importlib`, `argparse`, five `importlib` modules, `json`, `marshal`, the entry
  module, `shutil`, `textwrap`, `zipimport`). The fact is a string-set prefix, the same mechanism
  as finite key sets.
- **Order fact.** A site inside a function runs only after the function becomes callable.
  `search_function` escapes only through `codecs.register` at line 162, and `expanduser` exists
  only after `os` finishes. A module in the unconditional top-level import closure of `encodings`
  or `os` therefore initializes before either site can run. That frees 8 more (`__future__`,
  `_abc`, `_collections_abc`, `_sitebuiltins`, `abc`, `encodings.aliases`, `os`, `types`). The
  namespace graph's foreign readers decide whether the function escapes earlier.
Together they free 21 of the 44. The other 23 are imported both by the program after `encodings`
and inside the `encodings` closure. They need a dynamic ordering fact: initialized before the
first codec lookup that misses the codec cache. No static fact proves that today.

**Third consumer: init-dominated cell reads (lane initonce, HF-846, 2026-11-14).** A read of an
`InitOnce` cell `M.n` in `M`'s own code that runs only after `n`'s one store is one load:
`StaticCellLoad`, no operands, no unbound test, no retain. Integration decides it
(`static_module_cells.init_dominance`) over the init chain (`closed_world_bindings.InitChain`):
the init function and each body chunk called from exactly one site off every cycle, one CFG per
function (the frontend's `cfg_analysis`), a chunk's point counting as done after its call only
when it dominates every normal return of the chunk (an exit that no `exception_source: unwind`
landing dominates). In the chain the store must dominate the read. In one of `M`'s functions the
store must dominate every point at which the function may start: each use of the object its
`func_new` creates (after a store that publishes it, during any other use; the metadata call and
the def's metadata attribute stores, `__annotations__`, `__annotate__` and `__type_params__`, run
nothing) and each direct call by symbol; a reference from another function of `M` starts it no
earlier than that function (a least fixed point, so recursion adds nothing); a reference from
another module, an unordered chunk, or no reference at all lets it start at any time, so an
import cycle never runs a dominated read early. The same chain now decides "unconditional" for
the F2 and `InitOnce` facts, which the old depth count lost after the first forward jump (every
class statement emits one). Each `InitOnce` read left checked gets a build diagnostic naming the
failed fact (`checked_init_once_reads`). The integration stamp is `{cell, init_once}`; the global
slot pass emits `StaticCellLoad`; `molt_codegen_abi::static_cell::generate_static_cell_load` holds
the meaning (the cell's offset, one load), and LLVM, Cranelift and WASM each select one load at a
constant address. Ownership has one more root fact, `static_cell_view_roots`: the cell owns the
object for the rest of the program, so nothing releases a view, an adopting call or a frame home
receives a retained reference, and a `Return` retains it. Module retirement now stores `None`,
never the unbound word, into each bound cell, as CPython's module clearing does: a finalizer that
runs module code during retirement reads an object. Measured at 20 times `bench_math_numeric`'s
size, interleaved against origin/main 8e517ccb32 (five runs each), release, macOS arm64, output
identical: LLVM 4.719 G → 3.806 G instructions retired (-19.3%; 786 → 634 per iteration), user
0.17 → 0.15 s; Cranelift 9.110 G → 7.546 G (-17.2%), 0.31 → 0.26 s. The `math` receiver read that
the closed-world binding keeps for its `NameError` is now a dead pure load, which DCE deletes. On
LLVM the loop's runtime calls are the four direct intrinsic calls (`sqrt` twice, `log2`, `floor`)
before and after, and compiled-chunk self samples fell from 332 to 226 of about 1,000 (`sample`,
200 times the size, warm binaries). Cranelift still calls `molt_is_truthy` and
`exception_pending` each iteration, before and after; that is the shared lowering's (HF-843).
Remaining: a method's read of its own class (`class_def` may run hooks), direct calls (HF-846
slice 2) and inline construction (slice 3).

**Fourth consumer: proven direct calls of module functions (lane initonce, HF-846 slice 2a,
2026-11-14).** A `call_guarded S [f, args]` whose callee `f` is an init-dominated read of an
`InitOnce(function)` cell is proven when the cell's one store holds the object of `func_new S`
(no closure), `S`'s def is synchronous with positional parameters only (the typed
`OpIR::direct_shape` fact the frontend puts on that `func_new`), the call passes exactly `S`'s
arity, and `S`'s entry adopts its arguments exactly when the call does (a zero-argument call
adopts nothing). Integration (`static_module_cells.prove_resolved_calls`) marks it
`proven_target`; any other such call gets a `closed_world_binding_fallbacks` diagnostic naming
the failed fact. An exact positional call of a positional-only def binds nothing, so no writer
fact for `__defaults__` or `__kwdefaults__` is needed; `__code__` cannot change, because a
cell-eligible module's program reads no code object (`code_rebinding`), and `__code__` accepts
only a code object. The late lowering enters `S` directly: no `FunctionDirectCallEligible` call,
no `CodeIs`, no slow call. The recursion check stays, inline on the thread record
(`RecursionAdmits`, `RecursionCount`, `RecursionRelease`; stage 2). Cranelift and WASM lower guarded calls in their own
backends and ignore the fact until they consume the late lowering. Calls with defaults, keywords
or `*args` keep the guarded path.

DCE now removes a literal materialization nothing reads (`ConstStr`, `ConstBytes`,
`ConstBigInt`): a literal allocates a fixed size, so it raises nothing (`allocation_failure =
"fixed"`; verified-subset contract, "Allocation failure"). `fib` had rebuilt its
own name literal on every call once `StaticCellLoad` stopped reading it (`string_from_bytes`,
`const_data_literal_lookup` and `memcmp`, about 25% of its samples).

Class facts, step 1. The binding flow made every class statement with a base non-plain, so each
subclass body "executed arbitrary Python" and every subclass was `dynamic`. A base read whose
binding is not invalidated and whose one source origin is a plain class statement (metaclass
`type`, no `__init_subclass__` in its base chain) now keeps the class plain. Under a closed
namespace premise, stable module classes and constructor folding use named writers (the HF-226
authority's own deferred writes and foreign writes, plus a module-scope rebinding walk) instead
of "the module namespace is observable", which any module-level call of a module function set.
`bench_class_hierarchy`'s `Leaf()` now folds to `object_new_bound`; its method calls still take
the method sites until closed-world dispatch (slice 2b) proves them.

Measured `bench_fib` (`fib(30)`, 2,692,537 calls, LLVM, release, macOS arm64), interleaved
against main, output identical, after subtracting the 11.7 M instructions of an empty program:
slice 1 took 1.381 G -> 1.278 G instructions retired, about 508 -> 470 per call; slice 2a takes
1.278 G -> 0.752 G (-41%), about 470 -> 275 per call. A C reference with one real call per call
retires about 9.5 per call. `bench_class_hierarchy` (26.1 G) and
`bench_method_default_binding` (2.196 G) do not change: their calls are method calls (slice 2b).

An annotated def lost this proof (2026-11-17, HF-847): `def fib(n: int) -> int` stores
`__annotations__` on its new object before the def publishes it, and the dominance rule counted that
store as a point where `fib` may start, so its own recursive reads stayed checked and its calls
guarded. The store runs nothing; with it admitted, `bench_fib` (annotated) goes 1.274 G -> 0.633 G
instructions retired on LLVM (-50%; about 469 -> 231 per call) and 2.214 G -> 1.548 G on Cranelift
(-30%), interleaved, three runs each, output identical.

#### List items (2026-11-14)

`xs[i]` and `xs[i] = v` compile inline on Cranelift, LLVM and WASM from one generator,
`molt_codegen_abi::list_item`, over the frame builder's primitives (the method site pattern).
The fast path admits an exact list at an inline-int index in range after the negative-index
adjustment: pointer and int tags, a list type id (`TYPE_ID_LIST` or `TYPE_ID_LIST_INT`), no C
view or sidecar, then a length load, one unsigned bounds compare and the element load. A generic
element is retained, and a compact int element is boxed inline. The aux kind alone admits
classless storage. An inline class lane requires a zero class edge. A store retains the new word,
stores it and releases the old one. A compact int list stores an inline int's payload. Everything
else (a subclass, a sidecar, a compact bool list, a bool, big-int or `__index__` index, out of
range, another container, a
free-threaded build) calls the runtime entry the site called before, which keeps IndexError,
`__index__` and subclass dispatch.

The storage layout made this possible: every list kind keeps one `#[repr(C)]` `MoltVec` whose
data pointer and length sit at `LIST_STORAGE_DATA_OFFSET` and `LIST_STORAGE_LEN_OFFSET` (`Vec`'s
field order is not an ABI). The storage kind is a heap fact, read from the type id at each
access, because a store can promote a compact list to generic words; no type proof selects it.
Ordinary exact lists allocate without a class lane. Native subclass instances reserve and
initialize a class edge through the subtype constructor.

Measured (release, macOS arm64, instructions retired, three interleaved runs per binary, output
identical), against the storage migration alone: the `isinstance(objs[i & 63], str)` loop
-17.1% on LLVM and -6.2% on Cranelift; `fannkuch_redux.py 9` -17.2% and -10.4%; `bench_list`
-2.5% and -1.0%; `bench_dict` within 0.4%. Before the change the LLVM loop called
`molt_getitem_method` every iteration (`index_impl` and `pin_item` held about 20% of self
samples); after it the read is inline and only `isinstance` remains a runtime call.

Exact tuples read inline from the same generator (2026-11-14). The aux discriminator admits
inline hash state without reading it. A tuple keeps a 64-bit length
word and its items inline (`TUPLE_STORAGE_LEN_OFFSET`, `TUPLE_STORAGE_ITEMS_OFFSET`, asserted
beside `TupleStorage`), so a tuple read is one bounds compare and one load from the object; a
tuple store is never admitted. The site's proven TIR type selects `ItemContainers`: `Tuple` and
`Lists` drop the other kind's tests, `ListsOrTuple` serves an unproven read. The choice never
admits another kind, which takes `cold`. WASM keeps one read body for every site, so it admits
either kind. Measured (LLVM, release, macOS arm64, instructions retired, three interleaved runs,
output identical, against main): `bench_tuple_index` 219.6 M -> 168.9 M (-23%),
`bench_tuple_pack` 489.2 M -> 393.5 M (-20%). Before, `index_impl` held 49% and 30% of their
samples; after, a sampled 1 G-iteration variant spends every sample in compiled user code.

The runtime's list entries lost their atomics and their nested GIL entry (2026-11-14). A tracked
Vec owner's mutation lock, publication generation and heap-edge count are plain cells in a GIL
build and atomics only with `free-threaded` (`backing.rs`, `owner_words`), as `RefCountWord`
is; a reentrant acquire under the GIL aborts instead of spinning. `MoltHeader::mark_contains_refs`
replaces 28 hand-written `fetch_or` sites; under the GIL a set flag costs one load. `list_append`
takes the caller's token, so `list.append` no longer re-enters the GIL, and a generic list goes
straight to `list_mutation::append`. The fused reductions (`ops_vec.rs`) run an `i64` prefix,
monomorphic over the reduction with checked add and multiply, before the general step, as
CPython's `builtin_sum_impl` keeps a C `long`. Measured (LLVM, release, macOS arm64, instructions
retired, interleaved, output identical, against main): `bench_prod_list` 186.2 M -> 113.1 M
(-39%), `bench_min_list` 299.3 M -> 180.4 M (-40%), `bench_sum_list` 272.7 M -> 179.2 M (-34%),
`bench_sum_list_hints` 272.4 M -> 178.0 M (-35%), `bench_str_startswith` 395.1 M -> 341.5 M
(-14%), `bench_str_find` 396.4 M -> 342.3 M (-14%), `bench_str_join` 367.2 M -> 353.8 M (-4%),
`bench_list_ops` 103.3 M -> 101.5 M (-2%). Remaining in the family: the compiled loop for a
proven `list[int]` reduction (HF-678), growth by `realloc` instead of allocate-and-copy, and one
append authority across the seven append and insert entries.

Remaining: Cranelift's proven-list lanes (`list_index_fast_path.rs`: raw-int results, a
loop-hoisted storage observation, BCE and the sum-reduction unroll) still duplicate the
meaning for proven sites. They retire when the late TIR stage carries loop-invariant storage
facts, so the shared generator can take a hoisted observation (HF-847); the generator already
serves every unproven Cranelift site and the generic store.

#### Sequence iterator steps (2026-11-28)

An `IterNextUnboxed` whose iterable no type proves (a parameter, a container
element, a join of kinds) called `molt_iter_next_unboxed` on every iteration:
293 instructions per element over an exact range, of which about 210 were the
runtime step (pc sampler, `probe_iter2`), against 8 for a proven counted loop.
`molt_codegen_abi::iter_step` now steps the runtime's plain sequence iterator
inline, as CPython 3.12 specializes `FOR_ITER_LIST`, `FOR_ITER_TUPLE` and
`FOR_ITER_RANGE`: a `TYPE_ID_ITER` over an exact list, compact int list, tuple
or unit-step inline-int range loads the item, advances the index and answers
not-done. Exhaustion, every other kind and a free-threaded build call the
unchanged entry, which releases the target exactly once. The iterator and range
payload offsets live in `molt_codegen_abi::iter_step` and the runtime's
accessors read them. The late TIR stage places the step by code temperature
(`fast_path_expansion::FastPathBlocks`, the rule value-level expansion uses:
every block of hot code, loop bodies of run-once code); `TIR_OPT_STATS=1`
prints each site's unproven-iterable class and placement. The design passed
a Goldfish review on 2026-11-28.

Measured (LLVM native, release, macOS arm64, three interleaved pairs, output
identical, against main 20422c64c4): `bench_generator_chain` 495.8 M -> 324.4 M
instructions (-34.6%; 433 -> 262 per element, C 7.9); `bench_struct`,
`bench_gc_pressure`, `bench_descriptor_property`, `bench_exception_heavy` and
`bench_itertools_tee` within 0.2%. Binary size: -16 bytes on five benchmarks,
+99,088 bytes (+0.36%) on `bench_itertools_tee`, whose stdlib closure has many
hot unproven loops. Cranelift (same method): `bench_generator_chain` 537.1 M ->
382.2 M (-28.8%), the unproven-range probe 731.1 M -> 451.2 M (-38.3%), binaries
+16,512 bytes and unchanged. LLVM wasm32 under `molt-wasm-host` with
`MOLT_WASM_PRECOMPILED=1` (without it, compiling the 8 MB linked module costs about
437 G host instructions and hides the loop): `bench_generator_chain` 1,381.8 M ->
851.1 M (-38.4%); per element, the slope between 1,000 and 2,000 outer iterations,
1,031 -> 503; app module 137,394 -> 142,946 bytes (+4.0%), linked module +9,344
bytes (+0.11%). The LLVM native probe moved 290 -> 112 instructions per element.
Next: `next(it)` through the same generator with a constant default
sentinel.

#### Fused tuple loops and range loops by producer (2026-11-28)

After generator fusion, `chain(range(500), range(500))` iterated its
`*iterables` tuple with a tuple iterator and each inner loop stepped an
iterator whose iterable no type proved (the tuple's item): 262 instructions
per element on LLVM against C's 7.9. Two TIR passes now open the producers.
`tuple_unroll` turns a loop over a tuple the function builds
(`BuildTuple` or the `tuple_new` carrier) into one copy of the body per item,
with the item bound in its copy; the last copy runs the exhausted test.
`range_devirt` now recognizes a range loop by the producer of its iterator,
not by syntax: the iterator may reach its one step through copies and
header arguments, the step need not sit in the header, and the range object
and its iterator may keep other uses (a tuple or frame state holding the
range, a frame state binding the hidden iterator), since a range never
changes and the step is the iterator's only consumer. The shared
recognizer is `iterator_loop::StepLoop` (one step per iteration, the step's
test dominating every latch, the iterator one `GetIter` outside the loop,
every other use of every value that may carry it an observation). The
counter advances at the body's entry, so a latch keeps its async-work poll
as its last action. Placement follows code temperature
(`FastPathBlocks`); the bound is 4 items and 4,096 operations in all
copies, so a `*args` forwarding chain or a short literal tuple fits and
code grows by at most the copies of one bounded body. `TIR_OPT_STATS=1`
prints each unrolled or kept tuple loop with its reason. A join the copies
create at an exception handler rides the edge's payload (the shared SSA
updater's payload mode).

Measured (release, macOS arm64, three interleaved pairs, output identical,
against main 33be80e88f): LLVM native `bench_generator_chain` 324.2 M ->
165.4 M instructions (-49.0%; 262 -> 103 per element, C 7.9, bar 16);
`bench_struct`, `bench_itertools_tee`, `bench_gc_pressure`,
`bench_descriptor_property` and `bench_exception_heavy` within 0.15%.
Cranelift `bench_generator_chain` 381.6 M -> 185.4 M (-51.4%; 319 -> 123
per element). LLVM wasm32 under `molt-wasm-host` with a precompiled
module: the 2,000-outer-iteration program 1,152.5 M -> 616.1 M (-46.5%),
473 -> 205 per element (slope between 1,000 and 2,000 outer iterations).
Size: LLVM `__text` of `bench_generator_chain` +3,136 bytes, the other five
unchanged, file sizes unchanged (page padding); wasm app module 142,937 ->
146,030 bytes (+2.2%), linked module +2,437 bytes (+0.03%). SQLGlot size was
not measured (its compiled build exceeds the 600 s cutoff, HF-847 V1-07
notes).

What remains per element on LLVM (103): `total` stays a boxed word (tag
test, unbox, add, rebox, a release and a retain), because `checked_int_loops`
refuses the outer loop (`Repair(JoinAtExceptionTarget)`) and each inner loop
(`NoProfitableRewrite`: the accumulator enters boxed); two async-work polls
(the consumer's latch and the generator's inner latch) and the spliced-frame
observed word. Next: guard the accumulator's entry value in
`checked_int_loops` as it already guards loop invariants, so each inner
loop carries `total` raw.

#### Fused counted loops: entry guard, builtin iterators, one poll (2026-11-29)

Three causes kept 103 instructions per element in the fused
`bench_generator_chain` on LLVM. First, `checked_int_loops` refused the inner
loops because `total` entered boxed from the enclosing loop
(`NoProfitableRewrite`). It now tests such an exact-int accumulator once at the
loop's entry, as it already tests loop invariants, and the fast loop enters
with its inline payload; a big int runs the slow loop from the start. Second,
each `chain()` call paid about 62,000 instructions: a spliced-frame bracket
(one link, five `molt_spliced_frame_bind_home`, one pop; each bind rebuilds the
code's slot plan) stayed around every `iter(it)`, because the operand's type is
not exact. A `GetIter` of a range or tuple the function builds runs the builtin
`__iter__` and runs no Python, so `prune_brackets` drops that bracket
(`native_iterator::callback_free_constructors`). Third, after fusion the
consumer's latch poll sat inside the generator's loops, which poll at their own
back edges, so every element polled twice. `async_work_poll::retire_spliced_polls`
retires an unconditional poll that serves no loop back edge and no call (J4,
the rule `retire_inlined_call_polls` applies to inlined calls); a poll on a cold
service arm or inside a spliced-frame bracket is never a candidate, and if
coverage would break nothing is retired. After it, every loop back edge and
every call that may run Python still polls, so a signal or `KeyboardInterrupt`
reaches the fused loop each iteration (differential
`tests/differential/stdlib/generator_chain_signal_backedge.py`). GIL
dependence (HF-980): none added; a retired poll served no back edge, so a
free-threaded safepoint at each back edge keeps its poll.

Measured (release, macOS arm64, three interleaved pairs, output identical,
against the tuple-unroll landing 1aa9400911): LLVM native
`bench_generator_chain` 167.2 M -> 98.3 M instructions (-41%; 104 -> 35 per
element, 324.2 M and 262 per element before tuple unrolling; C 7.9, bar 16);
the other five worst cells within 0.2%. Cranelift 185.5 M -> 111.8 M (-40%; 123
-> 49 per element). LLVM wasm32 (precompiled): the 2,000-outer program 616.8 M
-> 383.4 M (-38%), 205 -> 88 per element. Size: LLVM `__text` +9,664 bytes on
`bench_generator_chain` only; wasm app module 146,030 -> 160,390 bytes
(+9.8%), linked module +0.15%. The app-module growth is loop versioning, not
unrolling: each fused inner loop whose accumulator now enters guarded gets a
fast and a slow copy (four loops, 51 operations each), bounded per loop by
`checked_int_loops`' 2,048-operation budget. The split runtime that HF-869
budgets is unchanged. A probe with ranges of 5,000 puts the per-element
cost near 27 and each `chain()` call near 7,600.

What remains per element: the homes of `x` and `total` and the location word
are written every iteration. Frame-home placement fails those words because the
body's entry releases the generator's previous `elem` binding (a `dec_ref` of an
`int | None` value, which no exact fact proves finalizer-free), and a release
that may finalize is a reader. Next: carry the finalizer-free fact for a binding
whose values are all builtin scalars, so those writes move to the poll's cold
path.

#### Builtin-scalar joins release no finalizer (2026-11-29)

In the fused `bench_generator_chain` loop, frame-home placement kept the homes
of `x` and `total` and the location word in every iteration. One reader caused
it: at the body's entry, drop insertion releases the generator's previous
`elem` binding, a header parameter that holds `None` before the first item and
an int after. The exact SSA solver proves each input (`None` and the counted
loop's int) but gives the join no fact, since it keeps one exact type per
value, so the release counted as one that may finalize. Lattice rule
(`type_refine::with_builtin_scalar_joins`): an optimistic meet over block
arguments, through value-forwarding copies, whose every executable input is in
the exact scalar map (constructor-proven `int`, `bool`, `float`, `str` or
`None`, never an annotation or an int-like refined type) or is another admitted
join; the result is the `Union` of the members. No member is a user class or
defines a finalizer, so releasing such a binding runs no Python. Only
frame-home placement reads the extended map (its observer test and its
binding-release proof). A binding that can hold an int subclass or an object
with `__del__` gets no fact, and its homes stay current at each rebinding
(differential `tests/differential/basic/frame_home_finalizer_join.py`: a
`Noisy(int)` finalizer reads the consumer's `total` from `f_locals` and sees
CPython 3.15's value; placement trace: the words of `mixed_items` and
`object_items` fail, those of the builtin chain do not).

Measured (release, macOS arm64, three interleaved pairs, output identical,
against bffc38154): LLVM native `bench_generator_chain` 97.9 M -> 90.7 M
instructions (-7%; 35 -> 28 per element; a probe with ranges of 5,000 puts it
near 19, bar 16, C 7.9); the five other worst cells unchanged. Cranelift
112.2 M -> 100.5 M (-10%). LLVM wasm32 (precompiled) 88 -> 49 per element.
Size: LLVM `__text` +3,648 bytes on `bench_generator_chain` only; wasm app
module 160,390 -> 164,735 bytes (+2.7%), linked +0.05%; the writes move to cold
paths, nothing is unrolled. The hot loop is now the counter step and test, the
spliced-frame observed test, the checked add and the back-edge poll (15
instructions on LLVM).

#### Field facts: a field's type is the join of its stores (2026-11-29)

`bench_descriptor_property` reads `container.x`, a property over `self._x`,
in a loop. The read was already a fixed-offset load, but its value was
`DynBox`, so `total += container.x` took the tag test, unbox, rebox and
reference counts each iteration. Type flow now builds design 78's field fact
(section 3.3) in `type_flow/fields.rs`: `FieldFact(C, offset)` is the join,
over every writer in the closed world, of the exact type stored into that
field of an instance of exactly class `C`. A fixed-offset store on a receiver
the exact solver proves is `C` contributes its value's exact type. A
fixed-offset store on an unproven receiver withdraws every class's field at
that offset. A named store or delete withdraws that name, on the receiver's
class when proven, else on every class. A read on an exact receiver of `C`
then carries the fact as its exact result proof, and `checked_int_loops`
seeds a raw lane from an exact-int field read as it does from an exact-int
call: one inline-tag test, then a checked machine add.

Writers the backend cannot attribute to a field are refused in the frontend,
in the same bookkeeping `exact_receivers` reads (`PythonSourceDemands.resolved_initializers`,
its generalization to the initializer). A class keeps its row only when
every call whose candidates contain it has the class as its sole candidate,
passes positional arguments only and lies in the class's own module; neither
the class nor an instance reaches code the analysis cannot follow (so `copy`
and `pickle` state, `type(obj)` and native code refuse it); no call or
class-level selection enters the initializer directly; no other class
selects it (a subclass's `super().__init__`); and no instance attribute write
is anything but a plain store (a computed name, `setattr` or
`object.__setattr__`, or a `__dict__`/`__class__` replacement). The frontend
then marks `__init__` `entries_resolved` only when each of those sites
lowered to a direct entry (allocation plus inline or direct initializer); a
runtime class call would enter the generic body unseen. A body with
`entries_resolved` that no call names joins no store: its generic store of
an unknown argument would otherwise make every field `DynBox`. Every field
that keeps no fact says why in the type-flow report (`MOLT_INLINE_STATS=1`,
`[field_facts] class:m:C.x: no fact: <writer>`), and a refused initializer
names its site in the constructor diagnostics. Differentials
`tests/differential/basic/field_fact_*.py` cover each writer against CPython
3.15: a float reaches the field and the loop must add it.

Measured (release, macOS arm64, three interleaved pairs, output identical;
per iteration from the slope between 500,000 and 5,000,000 iterations):
LLVM native `bench_descriptor_property` 93.5 M -> 81.6 M instructions (61 ->
38 per iteration; C 3.8, bar 8), `__text` +2,432 bytes. Cranelift 112.0 M ->
93.5 M (97 -> 60), `__text` +4,928 bytes. LLVM wasm32 (precompiled) 263.9 M
-> 247.7 M (114 -> 82); app module 123,181 -> 129,079 bytes (+4.8%, the
fast and slow copies `checked_int_loops` now makes of the two `while` loops,
bounded per loop by its 2,048-operation budget), linked module +0.07%; the
split runtime HF-869 budgets is unchanged. What remains on LLVM: the
`FieldGet` site body re-admits the receiver (object type and no instance
dictionary) every iteration; the read may raise when the field is missing,
so an exception check follows it and the frame homes of `i` and `total` stay
current at it. Next: a presence fact (every construction stores the field
before the instance escapes) makes the read nothrow, and the homes then move
to the poll's cold path.

#### Tee readers (2026-11-29)

`next(reader)` on an `itertools.tee` reader was a direct
`molt_next_builtin(reader, missing)` call: `iteration_step`, `native_step`,
an exception-stack scope, the attached `molt_itertools_tee_next` wrapper and
the block logic, about 1,700 instructions per C-bar iteration (two `next`
calls). The compiler now proves a reader by its producer: an unpack result of
a direct call whose typed runtime id is `molt_itertools_tee`
(`passes/tee_readers.rs`, in the TIR module phase; the closed-world bindings
complete the intrinsic's trailing default `n` from the manifest, so
`itertools.tee(it)` is that direct call). Such a `next` carries
`inline_tee_step`, and the shared walker emits
`molt_codegen_abi::tee_step::generate_tee_next` on Cranelift, LLVM and
wasm32. A reader behind the leader loads its block's value and advances its
cursor. The leader requires room in the block and a clear `running` flag,
pulls through the shared sequence-iterator step (`iter_step`'s
`step_sequence_item`) and appends the value. A block end, a non-sequence
source, exhaustion, re-entrancy and a free-threaded build call the unchanged
`molt_next_builtin`, the one authority for every other case. `TeeCursor` and
`TeeBlock` moved to `molt_codegen_abi::tee_step`, so the runtime and the
generator read one set of offsets.

Measured (release, macOS arm64, the C-bar program `itertools_tee`,
instructions per iteration from the slope between 100,000 and 300,000
iterations, interleaved, output identical, against main 63b7ba88f5): LLVM
native 1,749 / 1,731 -> 426 / 422 (two pairs after a first-launch pair;
the instruction tool's 5-launch view: 1,735.1 -> 424.2; C 18-20 on this
host, CPython 3.12 1,347); Cranelift 1,795.8 -> 512.6. Binary sizes are
unchanged (12,180,256 bytes LLVM, 13,074,672 Cranelift). wasm32 output
matches CPython (differential); its instruction count was not measured.
Differential `tests/differential/basic/tee_reader_inline_step.py` covers
lockstep reads, a reader 130 values ahead across block ends, shared
identity, tuple, generator and mutated-list sources, exhaustion, a
re-entrant source and `copy.copy` of a reader.

What remains on LLVM (424, bar 2x C): each `next` materializes its default
through a `molt_missing` call (2 per iteration, call census); the items are
`DynBox`, so `total += left + right` takes tag tests and boxed adds; the
homes of `left`, `right` and `total` are stored each iteration; the leader's
pull dispatches on the source's kind.

The missing sentinel (2026-11-29). Each `next(reader)` built its default
with a `molt_missing` call: an attached entry, an exception scope and a
retain of an immortal object, 2,000,000 calls in a 1,000,000-iteration run
(call census). The walker now lowers the `missing` kind as a site
(`SiteBody::Missing`) of one generator,
`object_lifecycle::generate_missing`: the thread record's `MissingSlot` word
lends the slot, one load reads the singleton, and an `or` boxes it. A record
that lends no slot, or a singleton not yet created, calls `molt_missing`. The
singleton is immortal, so the word binds unowned and moves no reference; the
plain-instance allocation reads its field initializer through the same
helper. Every `missing` site in every program takes the site, on Cranelift,
LLVM and wasm32. A `range_new` input proves that a tee reader yields exact
integers. The `next` call inherits this fact only when its default resolves
to the missing sentinel. Exhaustion then raises. A supplied default can
be any object and still goes through the same reader step and runtime
miss path (`passes/tee_readers.rs`, HF-1029).

Measured (release, macOS arm64, `itertools_tee`, slope 0 -> 200,000, three
interleaved pairs, output identical, against 0aa84fa199): LLVM native 421.8 ->
304.6 per iteration with the sentinel read, 303.3 -> 297.0 with the `int`
proof (423.8 -> 295.2 together, -30%; C 14.3, bar 29); Cranelift 515.7 ->
385.4 together (-25%). Binary sizes are unchanged (10,460,920 bytes LLVM,
11,285,320 Cranelift). wasm32 instructions per iteration were not measured.

What remains (295): the buffered step itself. Each value is written to the
shared block and read back, the leader's pull dispatches on the source's type
id, the item is retained twice, and the homes of `left` and `right` are
written with a release of the old value before the next `next`, which can
raise. Two buffered steps alone cost about 80 instructions, so this shape
cannot reach 29. Next: readers over a range become loop cursors, and every
exit of the cursor loop materializes the runtime readers before any observer
runs (hotcode.design3.md, for review).

#### Pair loops (lane pair-unpack, 2026-11-17)

`for k, v in d.items()`, `enumerate` and `zip` loops stepped the iterator
(`molt_iter_next_unboxed`, which built a pair) and then unpacked it (`molt_unpack_sequence`):
two runtime calls and a tuple per item. When no Python code can name the item, the TIR pass
`pair_unpack` fuses the two into `IterNextUnpack2`, one call to `molt_iter_next_unpack2` that
writes two owned words (lowering rules in `0190_LOWERING_RULES.md`). The proof: the unpack is the
item's sole use, it has two targets, it lies on the single-entry not-done continuation, only
frame locations equal to the step's and operand-free checks lie between, and the step's and
the unpack's observations name one handler; CPython also runs nothing between `FOR_ITER` and
`UNPACK_SEQUENCE`. A dict items iterator's row, an enumerate counter and item, and a two-input
zip's items move into the words with no new tuple, and the iterator's result cache keeps them
until the next step, as CPython's result-tuple reuse does: a target deleted in the body is
finalized at the next step, not at the `del`. Any other item takes one ordinary step and then
`UNPACK_SEQUENCE`. `TIR_OPT_STATS=1` prints each fused and refused site. The entry retired
`molt_iter_next_dict_items`, whose fallback ended the loop silently on a non-pair item.

Measured 2026-11-17 (macOS arm64, release, instructions retired, median of 3; each program also
builds its input once): `{v: k for k, v in d.items()}` over 100k items x 30 6.225 G -> 4.973 G
on LLVM (-20.1%), 6.160 G -> 4.879 G on Cranelift (-20.8%); `for i, x in enumerate(xs)` 100k x
30 3.411 G -> 2.354 G (-31.0%) and 3.659 G -> 2.575 G (-29.6%); `for x, y in zip(xs, ys)` 3.439
G -> 2.532 G (-26.4%) and 3.679 G -> 2.733 G (-25.7%); `bench_dict_comprehension` 0.703 G ->
0.661 G (-6.0%) and 0.696 G -> 0.652 G (-6.4%). Keeping the last pair in the result cache costs
about 270 instructions per item on phase C (4.150 G without it). Remaining in the family: the
cache refill is needed only when the loop body can unbind a target before the next step, a
static fact the pass could carry; the step is still a runtime call per item, and a proven exact
dict or enumerate-over-list loop needs no call at all (the late TIR stage would read the row or
the list slot inline).

#### Builtin layouts (design round, 2026-11-20)

**Problem (measured).** User classes have fixed field layouts in codegen: a proven field read is
`molt_codegen_abi::field_slot`, machine code in the shared walker. Builtin types have no such
authority. A read of a builtin object's typed member goes through `molt_get_attr_object_ic` and
then a member getter. `bench_exception_typed_fields` (release native, main 6c6b246fa5, census and
in-process sampler): 6 member reads per iteration cost 12 of 32 runtime calls; samples under
`molt_get_attr_object_ic` and `molt_exception_member_get` are 14.6% + 3.5% = 18.1% of the run. The
rest is construction (31.2% under `molt_exception_new_builtin*`), releases and arithmetic.
`bench_weakref_native` and `bench_object_class_lifecycle` were profiled the same way: their cost is
the generic call path (`call_bind_with_arguments` 84.7% and 90.0% inclusive: `type.__call__` of
`ReferenceType`, the bound `__call__`, `Plain()` through `molt_call_bind_ic_owned`), the hash
dispatch and the terminal release. A layout load removes little there until the call itself is
direct, so they consume this ABI only where a profile shows layout access.

**Weak reference hash (HF-944, HF-817).** The inherited native prefix of
`ReferenceType` owns the signed hash word. It precedes subclass slots and the
instance dictionary. Only the runtime reads it. A valid cached value needs no
registry lookup. On a miss the registry pins the target and releases its mutex
before calling Python. A recursive call may publish an intermediate hash. Each
pending call publishes its own result or restores the unset sentinel on error
while the registration is still current, then releases the pin outside the mutex.
A death callback can therefore read the completed hash. Referent death preserves
the hash. Detaching the registration clears it before any callback can reenter.

The November experiment in `c3e7c841f0` measured three paired instruction
reductions of 1.70–9.75% on native macOS arm64 against `6369ff366d`. It traded
one registry field for an eight-byte payload word. These measurements motivated
the storage choice. Current throughput and overall size remain unqualified.

**Authority.** `molt-codegen-abi::builtin_layout` owns every builtin object layout that compiled
code reads: the heap type id, the word slots of the fixed prefix, and per typed member its slot,
storage policy and missing-read rule. The exception family moves there from
`molt-obj-model/src/exception_layout.rs` (with `exception_kinds_generated.rs`; the
`tools/gen_exception_kinds.py` model output and its generator manifest row move in the same
commit). `molt-obj-model` already depends on `molt-codegen-abi`, so the reverse placement would be
a cycle; `molt-obj-model` re-exports the module, and the runtime's private slot constants
(`EXCEPTION_MSG_SLOT` .. `EXCEPTION_TYPED_TAIL_SLOT`, `builtins/exceptions.rs`) become reads of the
ABI's constants. One table: the runtime allocates, reads and writes by it, and codegen reads by it.
A later builtin family (weakref, slice, range, the C-API projection) adds its rows to the same
module, never a second table.

**Fact.** A value has a builtin layout fact `(root, exact)` when the frontend proves its layout
root. Producers, slice 1: the tag constructions (`EXCEPTION_NEW_BUILTIN*`,
`molt_exception_new_builtin_kw`): the result's class is the named builtin, or the builtin
`OSError` subclass errno promotion selects; both keep the class's layout root, and no user class
can be the result. Later producers: a handler binding whose classes are proven builtins, where the
closed world holds no user subclass of the root that overrides the member or defines
`__getattribute__`/`__getattr__` (the writer, when one exists, is that class statement, and the
build diagnostic names it). The fact rides the exact-class map behind `_exact_class_for_value`
(today user `ClassId`s) as a second kind, so it lives on the SSA value and crosses lowering
unchanged. A builtin exception instance has no `__class__` writer: CPython refuses `__class__`
assignment to a non-heap builtin type, and Molt follows.

**Operation.** `builtin_field_get(value)` carries the member as a typed id
(`ExceptionTypedField`), never an offset or a spelling. molt-ir has no codegen-abi edge, so the
shared walker (`codegen_ssa`, Cranelift and LLVM since W3; WASM through LLVM) lowers it once
through one codegen-abi generator, `generate_builtin_field_get`, beside `field_slot`:

```text
  p = unbox_ptr(value)                         ; the fact proves a pointer
  w = load [p + slot(field)]
  Object:      if w == MISSING: missing_read    ; None, or cold (AttributeError)
               else retain w
  PySsize:     if w == -1 and missing_read == AttributeError: cold
               else box_int(w)                  ; inline int, else cold box
  RuntimeMessage: the message slot, as Object
  free-threaded: cold
```

`cold` is the runtime getter (`molt_exception_member_get` through the member's descriptor), kept
only for the raising and boxing edges. The proven path makes no runtime call.

**Refusal.** An unproven read keeps the generic attribute path. The frontend pass that refuses a
read whose receiver may be a builtin exception says why in a build diagnostic: no layout fact, the
member is not a typed field of the root, or the overriding subclass by name.

**Adversarial review against the code (2026-11-20).**
1. *Slot arithmetic.* `exception_typed_tail_slot` counts only non-`RuntimeMessage` policies after
   `EXCEPTION_TYPED_TAIL_SLOT`; `RuntimeMessage` fields read `EXCEPTION_MSG_SLOT`. The generator
   takes the slot from the same function moved into the ABI, so it cannot disagree with the
   allocator. A unit test pins every family's slots against the runtime's allocation size.
2. *Missing marker.* Object fields hold `MoltObject::pending()` when absent
   (`exception_field_missing_bits`), not None, and `del` of an object member writes it back
   (`exception_typed_field_delete`); a deletable `PySsize` member is reset to its default. The generator compares
   with that constant, which moves into the ABI too; a deleted member reads per its rule.
3. *`characters_written`.* `PySsize` with `AttributeError` on -1: the one raising read; it stays
   `cold` on -1.
4. *Errno promotion.* `OSError(2, ...)` builds a `FileNotFoundError`; its layout root is `OSError`,
   so the fact is the root, not the named class.
5. *Writers between construction and read.* A store to a writable member (`e.name = v`) replaces
   the word in place through the same table; the load reads the current word, so no fact
   invalidates. The fact never claims a member's value, only its slot.
6. *Foreign exceptions.* A C-API exception is `TYPE_ID_FOREIGN`; no producer gives it a fact.
7. *Free-threaded builds.* As `field_slot` invariant 5: a word load then retain is safe under the
   GIL only; the free-threaded build takes `cold`.
8. *Subclass overriding a member.* Construction facts never name a user class; a handler fact
   refuses when the closed world holds such a subclass. Differential coverage: a user subclass
   that overrides `name` keeps the generic path.
9. *C-API views.* An exception with a C-API view (`HEADER_FLAG_HAS_ABI_VIEW`) keeps its Molt
   slots authoritative: every runtime write updates the slot, then refreshes the view
   (`exception_typed_field_delete`, `exception_typed_field_replace_internal`), and the runtime
   getter reads the slot without the view. The load reads exactly what the getter reads.
10. *Wrong layout.* `exception_typed_field_policy` refuses a member the instance's layout lacks.
   A fact names the root, and the root fixes the layout kind, so a proven read never needs that
   refusal; a debug build asserts the layout-kind word.

**Proof per slice.** The census shows zero `molt_get_attr_object_ic` and member-getter calls on
proven sites; differential tests over every typed member on native and LLVM (missing members,
`del`, a user subclass that overrides a member, errno promotion, `characters_written`); an
instruction A/B, interleaved, median of 3, output identical. Ledger rows HF-561 and HF-847.

#### Proven instance layouts through a loop (HF-1476, 2026-12-23)

Follow the bound result and its storage through one shared late-TIR region.
Stage 3 resolves binding, stage 4 guards facts a writer can change, stage 7
exposes the initializer and reads, and stage 6 carries values in SSA. Each
backend selects the resulting ordinary operations. Land the sites separately,
in the following order, with their own instruction slopes.

| Site | Proof and operation | Possible writer or observer |
| --- | --- | --- |
| Read | The receiver has an initialized slot of known representation. Resolve ordinary lookup, descriptor, owner and offset. Tuple payloads require a proven index and length. Emit a load or forward the dominating store. | Instance overrides, slot deletion, aliased stores, assignment to `__class__`, changes to the MRO, descriptor or `__getattribute__`. |
| Construct | Resolve the class value, metaclass call, C3-selected new and init, arguments, defaults and result class. Prove a fresh fixed layout and ordered stores without interception or escape. Allocate, initialize the header and emit N ownership-correct stores. Preserve evaluation, factories, validation, post-init, OOM, unwind and partial destruction in order. | Rebinding, class or base writes including `__bases__`, metaclass hooks, new returning a different type, initializer or descriptor mutation, callbacks publishing self. |
| Loop cell | Prove no observer between module writes. Carry the value and its owner in a loop phi. Publish before visibility and on normal, break and exceptional exits, preserving zero trips and unbound state. | Globals, frames, tracing, imports, concurrent readers and reentrant decrefs can observe intermediate values. Calls and dictionary aliases can write. Flush before observers and reload after writers. Retain every visible write and finalization. |

Use a stable fact directly. Otherwise guard the actual binding or layout epoch
before its first dependent operation under the runtime's mutation protocol.
Without synchronization keep generic access. On a miss resume at that operation
with live values and committed effects. Never replay arguments or construction.
Scalar replacement separately requires unobservable allocation, identity,
lifetime, GC and failure.

`ClassReach` and C3 for definition, construction and escape eligibility exist
only in 2d5665aea0, which is not on main: derive them again from the value-flow
solver's class facts, not from that commit. Eligibility alone cannot prove the result class. The compiled `__init__` is
the one statement of the initializer's effects, also for a data class, whose
`__init__` is compiled from the library's own text (HF-1479). `InitPlan` and
`InitStore` are deleted with that work. A call of `object.__setattr__` with a
constant name, on a proven fresh receiver of a known class, is the field store
when the name finds no data descriptor or finds the slot's own. This holds for
each class, frozen or not. Use the epoch and offset validity in
`field_sites.rs` (43, 112, 164, 254).
A cache hit still pays dispatch. Use 7a4b2cbc58 for guarded calls and
760c8a2385 and e000b88ee6 for module cell and slot facts.

**Measure pointer custody first.** In `runtime/molt-obj-model/src/lib.rs`,
`from_ptr` (376) gates `register_ptr` on debug assertions. Reboxing can repeat the
counter, lock and shard lookup (137). Ordinary `as_ptr` (435) decodes directly.
When the registry exists, `release_ptr` (263) probes `OpaqueShard.by_ptr` before
the ordinary shard. Dev self costs of 6.9k for registration, 10.9k for
`DefaultHasher` and 7.2k for `hash_one` are loop-wide. Count release call edges
per construction. If ordinary destruction probes the opaque map each time, land
that repair separately before Construct. Route destruction by proven ownership
kind. Only exported opaque handles need reverse lookup and generation. Keep
ordinary owned references in SSA, record diagnostic provenance once per
allocation where required, and preserve raw clients and stale-handle rejection
(be1155ce30, 72c07bf1be; d43dab3cbf is not on main).

**Acceptance.** Measure the matched release LLVM and clang `-O2` instruction
slopes again first. The earlier figures (33,172 vs 4.0 per iteration, run
79159190) have no kept receipt and are a prediction, not a baseline. Then show identical results and
escaping work. Hold out a plain `__slots__` class and a frozen dataclass. A data
class (plain, frozen, slots, with a default) and the same class written by hand
retire equal instructions per iteration on LLVM and Cranelift. Count
allocations, stores, attribute dispatch, module publications and registry probes
separately. Check CPython parity after each mutation above, reentrancy, exceptions
and zero trips. Attribute each residual gap to its observable.

### 4.6 Reference counts

- Values whose TIR type is an immediate carrier (`I64` within the tagged range, `Bool`, `None`,
  `F64` boxed as NaN) get no count operations.
- Other increments are inline: tag test, header load, immortal test (PEP 683), add. Decrements are
  inline with a cold call when the count reaches zero. Under free threading the generated sequence
  compares `ctx.owner_thread_id` with the object's owner and uses the non-atomic local count when
  equal (PEP 703 biased counting); the sequences come from one spec in `molt-codegen-abi` (HF-205).

#### Allocation and collection at the C bar (family Z, 2026-11-29)

Instructions per loop iteration, macOS arm64, release, `--python-version 3.15`, minimum of 3,
output identical to CPython (C: clang -O2; CPython 3.15 `-I`). Slices L1/L2 (list and dict
storage owners inline in the object; literal dict tables sized for their entries), C1 (the
collector skips the traversal of an edge-free list, keeping it a full candidate), L4 (inline
`list.append` from one `molt-codegen-abi` generator) and S1 (`ObjectAllocPlanned`, a planned
class allocation with allocation-only effects):

| cell | Cranelift before / after | LLVM before / after | C | CPython 3.15 |
|---|---:|---:|---:|---:|
| gc_pressure | 6,478 / 5,616 | 6,377 / 5,606 | 474 | 3,759 |
| struct_point | 553 / 553 | 375 / 373 | 0 | 1,718 |
| `d = {"memo": None}` loop | 2,343 / 2,204 | 2,310 / 2,168 | - | 528 |

LLVM per slice on gc_pressure: L1/L2 6,377 -> 6,024, C1 -> 5,758, L4 -> 5,637, S1 -> 5,606.
L3a then fills a string-keyed literal's fresh dict table in one batch (one commit of the
reference flag and structure epoch, no namespace notes): gc_pressure LLVM 5,606 -> 5,266 (Cranelift not
measured), the dict loop LLVM 2,168 -> 2,029 and Cranelift 2,204 -> 2,066.
wasm32 instruction counts for these slices are not measured.
Both cells stay far from the bar. struct_point waits on scalar replacement (S2/S3, HF-682): its
`Point` still escapes through the frame-home store of `p`. gc_pressure's remaining cost is the
dict and list construction and release paths and the collector's per-candidate work (HF-816).

Compact dict storage (2026-12-06, `runtime/molt-runtime/src/object/dict_keys.rs`). Every dict now
has one storage layout: the object holds `DictStorage` (block pointer, live and usable counts, key
kind, namespace binding, structure and layout epochs, mutation lock) and one `DictKeys` block holds
the index cells and the rows, as CPython's `PyDictKeysObject` does. Index cells are 1, 2, 4 or 8
bytes by table size; a cell read is one 8-byte load and a mask. An empty dict shares one immutable
static block. A dict is two allocations (object, block), not three, and the two inline
`TrackedVecBox` owners are gone: the block's charge is a pure function of its slot count, the lock
and both epochs live in `DictStorage`, and the buffer-export and heap-edge duties had no dict
reader. Instructions per iteration, arm64, LLVM release, `--python-version 3.15`, median of 5,
output identical: `d = {"key": i}` 1,821 -> 1,652 (CPython 3.12 398 including the loop), 2-key
2,079 -> 1,935 (CPython 613), gc_pressure 5,849 -> 5,621 with peak RSS 765 -> 611 MB (CPython 3.12
5,240), dict_comprehension 507.9 M -> 513.2 M total (+1.0%), json_roundtrip and struct flat. The
literal stays about 4x CPython; the next slice emits dict literal create and free inline from one
`molt-codegen-abi` generator.

### 4.7 Scalars in proven loops

Loop-carried values with an `I64` fact live in raw 64-bit carriers. Each add uses the hardware
overflow flag (`adds` + `b.vs`); on overflow the loop exits to a generic version of the same loop
with boxed values (loop versioning; no deoptimization runtime needed). Locals are written to their
frame homes only at observation points: calls to unproven code, raises, and suspension points.

Status (2026-11-16, HF-857): the versioning is `checked_int_loops` (exact transfer, no replay), and
the accumulator and counter are raw. `notry_rep` (`i % 3` / `total += i`, 30M iterations, release
LLVM) runs about 51 instructions per iteration: checked C runs it in 10.7 and plain C in 0.75. The
three frame-home stores and the checks after them are about 24 of the 51. Plan, in order:

1. **Homes never raise.** A home store raises today in two cases: a raw full-range int whose
   result view is boxed (the store allocates the box), and a raw float whose NaN tag bits are set
   (boxing allocates a heap float). Fix both by type: a home of a raw scalar holds the raw bits
   (`FrameHomeKind::RawInt` exists; add `FrameHomeKind::RawFloat`) and its observers box; and a home
   store whose result view is boxed requires a boxed operand (the representation plan boxes it at
   its producer, so the home and the view share one object). `frame_home_store` then joins
   `nothrow_copy_kinds`, check elimination and the exception-region verifier read the same fact,
   and the allocating store paths in both lowerers are deleted. Prerequisite (HF-866): today each
   consumer re-derives whether an op can raise from the TIR it sees; the proof must be recorded
   once on the op and read by the verifier, or every later nothrow proof fails verification.
   Status (2026-11-17, HF-866): a float never allocates when it boxes (a NaN with tag bits boxes to
   the default NaN, `molt-obj-model`), so the only allocating home write is a boxed view of a
   full-range raw int. `frame_home_placement` records the nothrow proof on every other
   `frame_home_store`; the effects oracle reads it for Copy carriers, so check elimination and the
   exception-region verifier see one fact, and a post-drop `check_exception_elim` deletes the
   checks. `frame_home_clear`, `frame_home_cell` and `frame_home_private_cell` allocate nothing
   and joined `nothrow_copy_kinds`. Open: the typed raw home store and the deletion of both
   lowerers' allocating store paths.
2. **Homes only at observation points** (partial dead-store elimination, Knoop, Rüthing and
   Steffen 1994): a home store sinks to the cold paths where its slot can be observed (the
   eval-breaker poll's service path, exception edges, calls to unproven code, suspension points,
   `FRAME_HOME_LOAD` of the slot, the overflow transfer of a versioned loop and the loop exits),
   as HotSpot spills at safepoints. The poll becomes an explicit `AsyncWorkPending` test with a
   cold block, so the spill lands there.
   Status (2026-11-17): landed for innermost loops as `frame_home_placement` (terminal drop
   phase, before location placement; one shared TIR pass for Cranelift and LLVM). It deletes a
   home store whose operand owns no reference (`Repr::carrier_refcount_is_noop`) and whose
   previous binding M2.1 proves finalizer-free, then writes the home from the SSA value that holds
   the binding before each reader (`frame_elision::op_observer`, a Python truth test, `Return`, a
   release that may finalize, and `frame_home_load`/`frame_home_take` of the slot), in the poll's
   cold block and on every loop exit edge. A non-poll check is not a reader: the raising operation
   wrote the homes, so a traceback shows the bindings at the raise. The same writer fact
   used in M2.1 keeps stores eager where a callback can replace a home through a frame proxy.
   `while_counter` (200k to 4.2M iterations, slope, release, macOS arm64):
   LLVM 32.0 to 18.9 instructions per iteration, Cranelift 191 to 176; CPython 757, C 1.26. A
   slot whose home a reader in a block every iteration runs would need keeps its stores (no gain).
   The location word is placed by the same pass, as a constant write whose readers are location
   placement's (`operation_reads`, `check_uses`, a return): a publication only a cold arm or the
   poll's service path reads moves there. The home-store nothrow proofs and the post-drop check
   elimination run first, since a check reads the location word. `while_counter` on LLVM: 18.9 to
   17.0 per iteration. What remains in that loop: the loop-invariant `is_inline_int n` branch, the
   compare, two checked adds and the pending-work test.
3. **Range-bounded accumulators**: when the trip count bounds the sum (`total <= n(n-1)/2 + n`),
   the accumulator is inline-safe and needs no overflow check or versioning; LLVM can then
   vectorize the loop as it does the C version.

### 4.8 Eval breaker

A poll is `ldr w, [ctx, #eval_breaker]; cbnz w, cold` at loop backedges and after calls that can run
Python code (CPython `CHECK_EVAL_BREAKER`; HotSpot safepoint polls). Producers set the word:
signal handlers, the GC scheduler on allocation thresholds, the async queue, and other threads'
stop-the-world requests. The cold path services the work and clears the word.

**Invariant J4.** Every return from a call that may run Python code is followed by a poll before
the next backedge, and every loop polls at least once per `CHUNK` (1024) iterations; signal latency
stays bounded. A loop whose body runs no Python code may poll once per chunk instead of on each
backedge (below). Check: `async_work_poll::polled_latches` names the backedges that need a poll
of their own.

**A counted loop polls once per chunk (2026-11-18).** HotSpot's loop strip mining, specialised to
Molt's counted loops (`poll_strip_mining`, first pass of the drop phase, backends that consume final
TIR). For an innermost loop whose exit test is `x < stop`, with `x` an inline int rising by a
constant of at least one (SCEV) and a body with one poll at its latch and no call, the loop carries
a chunk limit as a header argument and tests `x < limit`: the same compare, so the hot iteration
loses the poll's load, word test and branch. When the test fails a boundary block re-tests
`x < stop`, polls once and refills `limit = min(stop, x + 1024)` (only for `x` below the
inline-window top minus 1024, so the sum stays an inline int). Entry passes `limit = x`, so an empty
loop exits without a poll and any other polls once on entry, as its first backedge did. The
boundary re-enters the header with its own arguments, so only pure ops may sit between header and
test. Drop insertion and frame-home placement run after it and treat the boundary as the loop's
poll site. The limit is loop-invariant on the hot backedge; the inline-safe representation lane is
a greatest fixpoint so that such a phi stays a raw int. A pass refusal names its rule
(`poll_strip_mining::Refusal`, traced under `MOLT_TIR_TRACE_FUNC`). Cranelift gets it with the
walker switch (W3): its SimpleIR projection rebuilds a structured loop from one exit test.

The boundary polls before the body binds the iteration's values, so frame-home placement must name
each home's binding at the header. Two placement defects blocked that: the header's first meet
named a binding by its entry value, the refill join then carried that stale value, and the
absorbing `Unknown` kept every home eager in the loop (now optimistic phi matching: an arrival that
passes header parameter `p` through and still holds the header's previous state is consistent with
`p`); and a carried binding could not be written on a poll's cold path, nor carried when an inside
arrival came back current (now both). A `for` loop's binding lags its counter (it binds `i`, then
passes `i + 1`), so placement carries the lagged value and a body-ran flag through the hot loop,
which costs more than the poll (int_arith 11.0 -> 12.0 per iteration); the pass refuses that shape
(`LaggedBinding`). Slice A2 rematerializes the lagged binding as `counter - step` at the poll, with
an entry refill so the boundary is reached only after the body has run.

**An inlined call is no call (2026-11-18).** The placement pass marks the check after each call on
a body's first entry. When the inliner splices the callee, its body keeps the polls of its own calls
and back edges, so the check that followed the call keeps its poll only while it still serves a
back edge or a remaining call (`async_work_poll::retire_inlined_call_polls`). A poll left there
ran in a block every loop iteration runs, and frame-home placement must write every home before
such a reader. With that poll gone and DCE deleting dead block arguments (a dead phi had kept the
callee's name literal and its check alive), `call_two_args` went from 26.0 to 9.0 instructions per
iteration on LLVM (HF-847).

### 4.9 Literals

Each runtime state owns one literal table; a literal load at its use site is a table read
(CPython `co_consts`, HF-507). Revised after one Goldfish round (codebase-details and zoom-out).

**Problem (measured 2026-10-23, HF-507).** Native code builds every heap literal (`str`, `bytes`,
big `int`) in the function prologue on every call and resume, through `molt_string_from_bytes` and a
32-slot direct-mapped cache whose collisions allocate and free literals on each call: a function
with 8 cold `raise ValueError("...")` branches costs 27,693 instructions per call against 3,940
without them (CPython: 1,905 and 1,067). LLVM runs the constructor at every use, inside loops too
(`lowering/constant_ops.rs`); WASM builds stateful and jumpful functions' literals at entry and
others at each use (`function_frame/planning/mod.rs`, `constant_ops.rs`). Payload decoding is
shared (`molt_ir::literal_payload`); object construction is spelled three times.

**Identity.** Every runtime pointer comparison of names has a content fallback, so identity is a
parity question, not a correctness path. Parity rules: identifier-like strings are the runtime's
interned immortal singletons; other literals are one object per module, as CPython merges
constants per module (equal non-name literals in two modules are distinct objects).
`sys.intern(literal) is literal` holds in CPython, so `molt_sys_intern` adopts an already-immortal
literal instead of copying it (today it copies: a parity defect this work fixes).

**Design (stage A, closes HF-507).**
- *Table per runtime state.* Isolates each own a `RuntimeState`, an intern pool and a random hash
  secret, and a `str` caches its hash in the object, so the table lives in the runtime state beside
  `code_slots`, is created at init and is released at teardown; compiled code reaches its base
  through the execution context (HF-198).
- *Dense literal IDs.* The compiler assigns each unique (module, literal) a dense ID and emits the
  payloads as read-only data. The module component is a typed origin, not a name: generated
  bootstrap, chunk, poll and helper bodies today lack a complete originating code identity (lane
  w-startup, 2026-11-07), so each generated body carries its originating module's typed identity
  from the IR, and a body without one is a compile error. `ProgramSlotKind` stays a read-only index
  authority; the writable cells are runtime-owned. Symbol names use a digest of the payload, not its
  hex spelling.
- *One literal-load op.* A new opcode (row in `op_kinds.toml`) loads cell `id`; a zero cell takes one
  cold runtime call that builds the object through the normal allocation and intern path, makes it
  immortal unless it already is (pool, one-character and empty singletons), and publishes it with
  the `canonical_singleton` protocol (build, recheck, only the winner is made immortal, release
  store; the loser releases its copy). The load sits at the use, so a cold branch costs nothing
  until it runs. A `representation_facts` rule keyed on this opcode makes its result
  `BoxedImmortal`: a producer proof, which the RC contract admits (`inline_refcount.md`).
- *Consumers.* Native, LLVM and WASM lower the one opcode; the JIT is
  not affected (they do not consume `const_str`/`const_bytes`/`const_bigint` data segments).
- *Deletions.* Prologue materialization (native `prepare_heap_literals`, WASM entry literal regions)
  and `runtime/molt-runtime/src/const_data_cache.rs` with all its consumers (`builtins/strings.rs`,
  `object/ops_convert.rs`, `state/lifecycle.rs`, `object/immortal_owner_tests.rs`, `lib.rs`). The
  byte constructors stay: the WASM JS hosts and tests call them with transient buffers.

**Gate.** The 8-literal function within 10% of its no-literal variant's instructions on native;
`molt_string_from_bytes` absent from generator-resume samples (HF-229); LLVM and WASM baselines
recorded first (never measured) and the same gate applied; startup instructions not worse; binary
and WASM size recorded; differential tests for interned identity (`is` between identifier
literals, `sys.intern(literal) is literal`) and per-module distinctness.

**As built, stage A (2026-11-18).** The walker (`codegen_ssa::constants`: LLVM now, Cranelift after
the W3 switch) loads a str, bytes or big-int literal from its cell: one private, writable, 8-byte data
word per (kind, payload) in each object (`site_record`, symbol `molt_ir::code_slots::
literal_cell_symbol`, named by a SHA-256 digest of the payload). A zero cell takes one cold
`molt_literal_cell_fill`, which builds the object, publishes it with the canonical-singleton
protocol (CAS-free recheck under the singleton lock; only the published object is made immortal; a
racer's copy is released) and answers it; identifier-like and one-character strings are already the
interned immortal singletons. Two decisions differ from the design above: there are no dense ids or
per-runtime-state table, because a numbering shifts whenever a module gains a literal and would
change every function's TIR cache key, and an immortal object may be shared by isolates (PEP 683's
reason for immortality); and equal non-identifier literals share one object per object file rather
than one per module, which CPython leaves implementation-defined (it warns on `is` with a literal).
No new opcode: `ConstStr`, `ConstBytes` and `ConstBigInt` are the loads. The runtime's 32-slot
`const_data_cache.rs` stays until the W3 switch deletes Cranelift's prologue materialization, its
last per-evaluation consumer. LLVM release, instructions per iteration, interleaved against
bb4fc5942b, outputs identical: str_build 4,629 -> 4,325 (-6.6%, below Cranelift's 4,559); a function
returning eight str literals 3,850 -> 1,806 (-53%; its eight-int control 1,463.5 -> 1,464.9). The
eight literals still cost 23% over eight ints: the refcount traffic on immortal results, which a
representation fact (`BoxedImmortal` for the loads) removes next.

**Stage B.** Static immortal literal objects at build time are HF-673's first slice (one static-data
emitter for all build-time objects). Go only if stage A's remaining cost (cell test, first-use
allocations, startup) is measurable; the table, its init hook and the cold call (for kinds without
a static layout, such as big integers) remain.

### 4.10 Facts: what exists, what is missing

| fact | status | where |
|---|---|---|
| Stable module function bindings | exists, name-keyed | `frontend/lowering/sema_state.py:_module_stable_funcs` |
| Verified namespace premise over the closure | exists for discovery; frontend adoption open | `docs/design/verified_namespace_premises.md` (HF-226) |
| Callee symbol at a call site | exists as a string | `call_guarded` `metadata.target`; `type_hint="Func:<sym>"` (`frontend/visitors/call_dispatch_named.py:1262`) |
| Function arity, return, closure, definedness | exists, name-keyed maps in the backend | `known_function_arities`, `declared_func_arities`, `function_has_ret`, `closure_functions`, `defined_functions` (`fc/calls.rs`) |
| Op purity and may-raise | exists | `op_kinds.toml` purity tables |
| TIR scalar types | exists | `I64`, `F64`, `Bool`, `BigInt`, `Str`, `Bytes`, `None` |
| Argument custody per call | exists | `argument_custody` op metadata |
| Uses zero-arg `super`/`__class__` | exists | frontend `class_cell` |
| Thread record layout | exists, two fields | `molt-codegen-abi/src/lib.rs:165-168` |
| Object header layout | exists | `molt-codegen-abi` `HEADER_*` constants |
| `NativeSignature` per function | **missing** (pieces are name-keyed) | new typed fact in TIR |
| Call-site binding class (`Proven`/`Guarded`/`Monomorphic`/`Dynamic`) | **missing** as a typed fact | new, from binding flow |
| `GlobalSlot(ModuleId, k)` | exists for global reads and stores (`OpIR::global_slot`, `TirOp::global_slot`); `module.attr` sites open | layouts in the module registry (schema 6); `builtins/namespace_slots.rs`; `molt_codegen_abi::global_slot` |
| `FramePlan` (record or none, home count, class cell) | partial (runtime code-slot frame plan) | move to compile time |
| `FieldSlot(ClassId, j)` for attribute sites | **missing** at compile time (runtime site caches exist) | new, from class layout facts |
| Interprocedural may-raise summary | **missing** | new TIR analysis |
| Location table per code object | data exists on ops (`source_line`, `col_offset`) | new generated table |
| Whole-program writers per namespace entry | exists for module namespaces (HF-226); classes **missing** | section 4.5a |
| Class-hierarchy numbering | **missing** | section 4.5a |
| Reachable functions and intrinsics | **missing** | section 4.5a |
| Build-time initializable modules | **missing** | section 4.5a |

### 4.11 What this design refuses

- A pinned context register before measurement (prior art J): `ctx` is an ordinary argument.
- Landing-pad unwinding for Python exceptions (section 4.4).
- Name-matched fast paths (a `fib` or `sum` idiom match): every gain comes from the general
  mechanisms above (HF-185 records that the lost `vec_sum_int_range_iter` idiom hid the loop cost).
- Removing frame or traceback fidelity: every observation keeps CPython's answer (invariant I1).
- A second cache or registry beside an existing one: site records replace runtime-side site caches
  in the same migration.
- A runtime guard, cache or lookup on a fact the whole-program analysis proves (section 4.5a).
  Guards exist only where the program contains a possible writer.

## 5. Staged plan

Each stage is one complete migration: every backend (native/Cranelift, LLVM, WASM and the JIT),
every runtime consumer, the generated
layout, and the tests. The replaced lane is deleted in the same stage.

### Stage 1: frame records (first stage, concrete)

**Goal.** Replace the runtime-owned frame stack with records in compiled frames. Locations become
plain stores into the record. Frame objects materialize on observation.

**As built (2026-11-11).** Section 4.3 describes the landed design. It differs from the work list
below in four ways: records live in the per-thread frame arena, not in a native stack slot; the
record retains its function and code; the existing `trace_enter_slot` and `trace_exit` ops stay
(the entry's value now carries the frame's home count and clear order) and the shared generators
in `molt-codegen-abi` are their instruction selection on all three backends; and
`frame_context_set` stays for class-body frames only (stateful frames stopped publishing in
slice 2). The work list is kept as the
record of the original plan.

Measured (VERIFIED: macOS arm64, release, instructions retired from `/usr/bin/time -l`, median of
5 runs, identical output; base is main at 57c433cc8, head adds the inline push and pop):

| program | backend | base | head | change |
|---|---|---:|---:|---:|
| p8 call loop, 10 M calls | Cranelift | 21,007 M | 9,790 M | -53.4% (2,091 to 969 per iteration) |
| p8 call loop, 10 M calls | LLVM | 22,811 M | 11,005 M | -51.8% |
| `fib(32)`, 7.05 M calls | Cranelift | 16,031 M | 8,263 M | -48.5% (2,260 to 1,158 per call) |
| `fib(32)` | LLVM | 14,243 M | 6,116 M | -57.1% |
| `bench_method_default_binding` | Cranelift | 17,698 M | 11,708 M | -33.8% |
| `bench_method_default_binding` | LLVM | 17,884 M | 11,634 M | -34.9% |
| `bench_exception_heavy` | Cranelift | 24,358 M | 24,315 M | -0.2% |
| `bench_exception_heavy` | LLVM | 24,548 M | 24,508 M | -0.2% |

The LLVM rows include the guarded direct call (HF-821 D4) on both sides. Not measured: WASM (it
runs the differential cells, with no instruction row yet) and atomic-refcount builds, where the
record's two retains and each home release are runtime calls.

**Work.**

1. `molt-codegen-abi`: add `FRAME_RECORD_*` layout constants (prev, code, function, location,
   flags, homes base) and `THREAD_RECORD_FRAME_TOP_OFFSET`. Generate the location-table format.
2. Frontend/TIR: compute `FramePlan` per function at compile time (home count, uses class cell,
   suspends). Replace `trace_enter_slot`, `trace_exit`, `frame_context_set`, `line`, and the
   per-op column metadata calls with `frame_push`, `frame_pop` and `set_location(index)` ops
   declared in `op_kinds.toml` as `nothrow`, with their effect on the frame chain. Mark
   `frame_home_store` `nothrow`. Emit the per-code location table.
3. Native backend: allocate the record as a Cranelift stack slot; emit the four push stores, the
   pop store on every exit edge (normal return, exception return, the cold labels), and location
   stores before may-raise or may-observe operations only. Delete the emission of
   `molt_trace_enter_slot`, `molt_trace_exit`, `molt_frame_homes`, `molt_frame_context_set`
   (except functions with a class cell, which store argument zero directly), `molt_frame_set_col`,
   `molt_frame_set_line_col`, `molt_trace_set_line` (emission sites include `function_compiler.rs:1107`,
   `fc/funcobj.rs:108`, `fc/funcobj.rs:1154`, `shared.rs:1120`). The thread record pointer comes
   from the existing once-per-function `molt_thread_record` call until stage 3.
4. LLVM, WASM (shadow stack) and the JIT emit the same ops.
5. Runtime: delete `FRAME_STACK` and `TRACE_FRAME_PUSH_STACK` (`state/tls.rs`) and migrate their
   consumers (about 148 references in 30 files: tracebacks, `sys._getframe`, frame objects and
   `f_back`, `locals_proxy`, warnings, `module_get_global`'s active globals, `super()` context,
   async poll, generator activation, class init, the C-API hooks) to walk `ctx.frame_top`.
   Materialization and copy-out follow section 4.3. Generators keep their record in the payload.
6. Keep runtime-called Python frames (the generic entry, `call_function_with_arguments`) on the
   same record type: the generic entry pushes a record for the native body it calls, so one chain
   holds both.

**Settled phasing (2026-11-09).** Phase 1a: the `line` op stops costing a runtime call on native,
LLVM and WASM and stays a zero-cost statement marker. It keeps its other roles until a typed
statement-start payload replaces it: the megafunction split boundary
(`molt-tir/src/passes/megafunction_split.rs`), the native RC cleanup point (`fc/funcobj.rs`), the
SSA source-site fallback (`molt-ir/src/tir/ssa.rs`) and the markers the rewrites preserve. Phase
1b deletes `molt_trace_set_line`, its `MOLT_TRACE_LINE*` flags and its WASM manifest row after
HF-699 E2 releases the WASM ABI. Phase 2 makes the frame-home stores exception-free: the TIR
representation facts decide where a raw integer's view must be boxed, and a TIR pass inserts
`frame_home_box` with its exception check there.

**Measurable target.** Call loop (p8) from 3,623 to at most 1,900 instructions per iteration;
`fib` from 4,346 to at most 2,300 per call; method loop from 4,697 to at most 3,000. These budgets
remove the measured frame and location shares (51% of the call loop's samples, 48% of `fib`'s,
39% of the method loop's) and add about 10 instructions of stores. Runtime calls in `add`'s hot
path from 11 to 1 (the once-per-function `molt_thread_record`, removed in stage 3). `add` from 248
to at most 120 static instructions.

**Proof.** The traceback/frame differential families on native, LLVM and WASM; the new random-depth
traceback property test (invariant I1); generator and coroutine suites; the census that no backend
imports the deleted symbols; the 8 programs of this study as benchmark rows on native and WASM;
binary-size and startup comparison (section 6).

**Ledger.** Moves HF-185 frame-cost stages 2, 3 and 6 to done (one migration instead of three);
closes HF-261 (per-statement location calls); moves HF-229 (suspended frames box every value) to
the record-in-payload form.

### Stage 2: thread-record state and inline fast paths

Eval-breaker word and inline polls (J4); inline recursion depth; inline call admission for
`call_guarded` (callee type tag, execution kind and entry pointer read at generated offsets,
replacing `molt_function_direct_call_eligible` and `molt_handle_resolve`); inline reference counts
with immediate elision (section 4.6); `molt_dec_ref_obj`'s per-call header validation moves to debug
builds. Targets: inline-int loop 361 → ≤ 130 (it removes the measured 44% poll and 23% count
shares); call loop → ≤ 1,000; no count operation on an immediate in any of the eight programs.
Closes HF-185 stages 4 and 5, HF-205; moves HF-198.

### Stage 3: compile-time binding and the native calling convention

`NativeSignature` and the two entries (4.2); `ctx` as the first argument on every backend (HF-198
stage 2); module slot arrays and `GlobalSlot` sites (4.5); `Proven`/`Guarded`/`Monomorphic` call
sites; per-state literal tables with dense literal IDs (HF-507, 4.9); `runtime_generation` in the record (HF-200). Deletes
`molt_module_get_global` from module-function call sites, `molt_thread_record`, the
`pending_invocation` handoff, and `molt_string_from_bytes` in prologues. Targets: call loop ≤ 250
instructions per iteration; `fib` ≤ 300 per call. Closes HF-507, HF-200; closes HF-198; moves HF-79.

### Stage 4: inline caches in compiled code

Attribute, method, constructor and module-attribute sites (4.5) with typed name handles. A site
the whole-program facts prove binds statically with no guard (4.5a); the cache serves the rest.
Typed-layout deallocation: an instance of a fixed-layout class frees by its layout's field list,
without the generic edge-visiting cascade (`DetachedEdgeSink`, `clear_cycle_edges_with_sink`;
31% of the `struct` loop). Deletes runtime-side site caches that the site records replace
(`field_sites.rs` cached fields, `PinnedMethodIcEntry`). Targets (with stages 1-3 landed):
attribute loop ≤ 150; method loop ≤ 350; `struct` (p5) ≤ 600; `struct.pack` ≤ 2,000 (the
remaining cost is the format plan and the wrapper, both cacheable). Closes the HF-185 attribute and
`struct` rows, HF-202; moves HF-206.

Status (2026-11-12): method sites landed (section 4.5). Instructions retired, release, macOS
arm64, minimum of two interleaved runs, output identical, against main fc28795e05:
`bench_method_defaults` (5M calls, a default engaged on every call) LLVM 13.79 to 4.97 billion
(-64%), Cranelift 15.57 to 6.92 billion (-56%); p4 LLVM 10.42 to 1.95 billion (-81%), Cranelift
11.19 to 2.82 billion (-75%). The managed CPython 3.12.16 (-I) retires 8.36 and 4.25 billion; wall
time `bench_method_defaults` 0.14 s (LLVM) against 0.30 s. The method loop is 352 instructions
per call on LLVM, at the stage target before stages 1-3 finish. The recursion check is still two
runtime calls per site call (stage 2), and the module-level store in the benchmark's loop is now
its largest cost (`molt_global_slot_set`, 38% of LLVM self samples). Attribute and constructor
sites remain.

### Stage 5: exceptions

Native exception classes without the C-API detour; lazy tracebacks; class-handle matching (4.4).
Target: raise loop ≤ 1,500 instructions per iteration (CPython 2,038); `type(ValueError.__init__)`
prints `wrapper_descriptor`. These are the accepted stage targets, not current
qualification. HF-589 records the descriptor defect from the historical anatomy;
the refresh below distinguishes the current constructor from that old profile.
Independent of stages 1-4 except for the traceback buffer, which uses the stage 1
record fields `(code, location)`; before stage 1 it can use the existing frame entry.

#### HF-561 refresh and first implementation slice (2026-11-05)

At source `5bdef368edd3`, macOS arm64, logical release with the release-output
runtime, one million runtime-supplied user raises return the exact catch count
in 1.04 s real (0.96 user), against CPython 3.12.16's 0.08 s (0.06 user).
Native instructions are 23,744.456 per operation after subtracting N=0; the
loop/control work remains included. These are single baseline observations,
not a five-pair qualification or an improvement attributed to this slice.
The old C-API-constructor anatomy above is historical: emitted code now calls
`molt_exception_new_builtin_one`. Native exception descriptors already exist.

A five-second wall sample has 3,499 self samples. Structural managed subtype
queries contain 1,191 (34.04%); 889 (25.41% of the total) are descendants of ABI
owner-add/release inside those queries. These overlapping inclusive counts must
not be added. The constructor has 206 inclusive samples, traceback-prefix
capture 316, and frame-column calls 200. A cold first launch spent 93.09 s at
`_dyld_start`; retain that as startup evidence and do not subtract its wall time
from a warm run. It does not explain the steady-state exception gap.

The first change removes temporary tuple ownership from the canonical
`object/class_layout.rs::managed_subtype_relation`. A managed class owns its
immutable MRO. Under the supplied `PyToken` and with no callbacks, use the
existing scoped `seq_access::with_immutable_tuple_slice` to return the scalar
membership result. Exact class handles short-circuit. Nonclass and mixed/native
pairs keep the existing structural type authority and incoming-error behavior.
An unpublished MRO keeps the existing bootstrap traversal; no replacement
hierarchy, cache, native ownership protocol or corruption policy is introduced.
The duplicate metaclass membership scan in `attributes/mutation.rs` migrates to
this same relation. Native, LLVM and WASM consume the shared runtime algorithm.

The borrow cannot escape, allocate, call Python, or release an owner. A live
receiver, descriptor, constructor transaction or builtin table owns each class
through the query; `PyToken` carries current-thread GIL custody. The direct
entries are `try_is_real_subtype` and `is_real_subtype`; their instance-relation,
exception, descriptor, metaclass-construction, constructor, IO and mapping
callers preserve that ownership. Debug builds assert GIL custody. Remaining
MRO-view users compute different facts (first owner, protocol/field policy,
finalizer eligibility, layout sealing, hash or attribute declarations); retain
their existing pins, especially across callbacks. This is not a wholesale
replacement of callback-safe MRO views with borrowed views.

Two sequential independent read-only Goldfish reviews preceded implementation.
The design review found three medium gaps: transient-owner evidence, bootstrap
oracles and wall-cost methodology. The readiness review required closing the
caller/sibling lifetime audit. Responses: audit the actual symbolized scalar
machine-code path and retained sample ancestry for ownership work; net reference
counts prove lifetime balance only. Exercise the same independently specified
class graph before and after MRO publication, including a published C view,
positive/negative/exact/nonclass relations and pending-error identity. The
caller audit above closes the borrow prerequisite. Add no new event counter,
guard or receipt mechanism. The complete private design and review responses
remain in the lane evidence, outside tracked source.

Add `raise_user` and `raise_runtime` (`int("abc")`) to the primitive declaration
and its existing independent CPython output oracle. Preserve old workload bytes
and normalization. Expanded base/head boards must use identical workload identity
and an explicitly selected scratch ratchet, not the old fourteen-row identity.
Run five canonical pairs, with no axis regressing. Separately measure wall slopes
at N=0/K/2K, K=1,000,000, after one retained N=0 warm-up, in five alternating-order
target/CPython pairs. Require positive adjacent slopes agreeing within 10% and
median target/CPython ratios <=3 for both native and the canonical WASM runner;
retain all samples and runner identities. Fixed launch/JIT costs stay separate.

Semantic qualification uses exact CPython 3.12.16 on native, LLVM and WASM:
traceback text/lines, context/cause/finally, nested and bare/explicit reraises,
exception groups/except-star, generators and coroutines. Run direct readers,
whole touched-crate/reverse-dependency library cells in their declared profiles
and features, and one final plain-environment landing precheck. The first slice
alone does not establish the <=3x outcome. Reprofile its changed source before
choosing the next cost. Frame locations and traceback origin/propagation remain
HF-764's reserved authority until it lands; then merge it from main and reuse its
`LocationId`. Do not copy that implementation or create a second location table.

The completed five-pair expanded primitive comparison at `39c629c1a1` measures
the following native instruction slopes against exact CPython 3.12.16. The
codec repair and workload bytes are held constant across base and head.

| Caught raise | Base instructions/op | Head instructions/op | Base/CPython | Head/CPython |
| --- | ---: | ---: | ---: | ---: |
| User `ValueError("x")` | 22,947.928 | 15,585.818 | 11.2881 | 7.6672 |
| Runtime `int("abc")` | 26,318.134 | 21,726.307 | 3.1539 | 2.6084 |

These are diagnostic instruction measurements, not wall-time or release
acceptance. The outlined tuple-membership helper makes no calls. Its caller
invokes it and returns a published-tuple result before the bootstrap pin/drop
paths. A new sample has 2,517 self samples, with
managed ancestry at 69 (2.74%). Traceback prefix capture is 311 (12.36%), of which
308 descend from `record_exception_with_caller_frame`; frame-column work is 181
(7.19%). Terminal retirement is 696 (27.65%), including finalizer policy work.
These inclusive buckets overlap. The next frame capture/location change must
reuse HF-764's authority after it lands. Its branch deletes the old caller-frame
sweep; it was not an ancestor of main `5bdef368edd3` at this measurement.

Declared runtime semantic cells pass in dev, dev-fast and release-fast. Seven
selected exception differentials pass on LLVM and on WASM, including context,
finally, traceback access, `except*`, generator throws and nested reraises.
The native selection exposes invalid-handler `TypeError` values losing their
original exception context. Its current-base cause remains unisolated; the
full exception matrix, traceback text/lines and coroutine obligations remain
unqualified. Dynamic ABI calls per operation remain unknown; eliminating
owner-transition calls from this one path is a different claim.

The expanded primitive comparison reports no regression rows, but it does
report four required improvement updates and dataclass spread 2.382% against
its 1.400% bound. It is not a passing ratchet check. The default ratchet still
has the old workload identity: complete its consumer migration with qualified
calibration before landing the expanded declaration. Do not loosen its bounds
to hide this result. The wall goal is also unqualified: native sampling stops
on a guard custody failure, and the five WASM pairs have a descriptive median
slope ratio 13.0321 but fail the adjacent-slope linearity requirement. Retain
the evidence and resolve these obligations through their existing authorities.

#### A raise caught in its own function (HF-906, 2026-11-18)

`bench_exception_heavy` raises and catches a `ValueError` in one function every third iteration.
On LLVM it ran 11.26 G instructions before this section, against CPython's 3.90 G. A sample of the
20M-iteration build (2,300 samples, taken before the `tp_str` change) ranks the raise-path calls by
inclusive samples: object teardown 386, `trace_prepend` 254, `exception_new_builtin_one` 120,
`raise` 72, `exception_class` 56, `match_handler` 45, `context_set` 32, `prepare_raise` 31. The
handler-stack push and pop on every `try` entry cost 54.

The emitted code is an interpreter's round trip. `RAISE` publishes the pending owner in the thread
record, a check branches on it, and the handler reads it back (`EXCEPTION_LAST_PENDING`), clears it
twice and matches the class at run time. HotSpot C2 and Graal turn a throw caught in the same
compilation unit into a jump, and Graal's partial escape analysis then removes an exception object
that does not escape. Molt adopts that design in four slices. Each slice states its measured share.

- **S0, class-handle match and exact-class `str` (landed).** A handler whose names the binding
  proof resolves to builtin exception classes matches by `BuiltinExc` code
  (`EXCEPTION_MATCH_BUILTIN`, an `OR` per tuple item): no name lookup, no tuple, no handler
  validation. One dispatch serves both try lowerings and sets the handled exception before the
  clauses match, as CPython's `PUSH_EXC_INFO` does. `str()` of an exact builtin exception class
  reads the schema's effective slot: the class carries its kind, so no `__str__` lookup runs. A/B
  on LLVM in both heap layouts (HF-907): 11.25 G to 9.86 G (-12.4%).
- **S1, local transfer.** A TIR pass rewrites a `raise v` whose check targets a handler in the same
  function, when a builtin constructor (`exception_new_builtin_*`, tag T) produces `v`.
  `prepare_raise(v, missing)` folds to `v`. The raise and its check become a `__context__` chain
  (CPython `_PyErr_SetObject`) and a branch. The branch goes to the clause the generated
  `BuiltinExc` hierarchy selects for T, with `v` as the block argument that replaces
  `EXCEPTION_LAST_PENDING`. That edge has no pending state, so the handler-entry clears leave it.
  No clause matches: the edge publishes `v` and takes the existing re-raise path. Share: `raise`,
  `match`, pending read and clears, about 5%.
- **S2, lazy state.** The traceback entry, `__context__` and the handled-exception slot are written
  only on an edge an observer can reach. Those edges are an exceptional exit of the handler, a read
  of `__traceback__` or `__context__`, an op that can read `sys.exception()`, and an escape of `v`
  (a heap store, an argument to code without a proof, a return, a re-raise). A cold block on each
  such edge writes them. Share: `trace_prepend` and `context_set`, about 12%.
- **S3, scalar replacement.** When `v` does not escape, nothing allocates it. An op that reads
  `v` through a builtin slot (`str(e)`, `e.args`, the fused `int(str(e))`) reads the constructor
  operands from SSA. A cold edge that needs the object builds it there: HotSpot's
  rematerialization at deoptimization. Share: construction and teardown, about 25%, plus the
  `str` and `int` work these operands then fold.

The `try` entry push is CPython's exception-table trade in reverse. CPython pushes handled state
only when a handler starts (`PUSH_EXC_INFO`); Molt pushes on every `try` entry. Invariant I2
(section 4.4) owns that fix: move the push and pop into the handler.

#### Rendering and parsing in a handler (HF-906, 2026-11-21)

The retained in-process profile attributed 104 of 442 samples (23.5%) to
`int_from_str_of_obj`, the fused entry used by `int(str(e))`. The shared
exception renderer now pins a lazy single argument directly across callbacks.
The physical C adapter supplies its already-owned tuple to the same slot
algorithm, and an explicit `e.args` read still publishes a tuple.
`int()` parses exact strings before numeric protocol dispatch. String, bytes
and split-field conversions share the short ASCII decimal parse and the
general literal scanner. The scanner counts leading zeros toward the limit,
and the C Unicode adapter and managed parser share decimal normalization.
String subclasses retain their numeric slot dispatch when the base is omitted.

Release A/B on macOS arm64, base `dd0083af45`, best of three interleaved
instruction counts with identical output on each backend and CPython 3.15.2
`-I`. The prior sampler build used a different artifact from the A/B base.

| Workload | Cranelift base → head | LLVM base → head | CPython |
| --- | ---: | ---: | ---: |
| `bench_exception_heavy` | 8,864,195,192 → 7,238,290,792 | 8,665,241,694 → 7,039,822,677 | 3,892,470,436 |
| `bench_exception_typed_fields` | 6,062,296,847 → 6,063,312,351 | 5,966,050,768 → 5,964,420,650 | 1,797,934,724 |

The heavy workload saves 18.3% on Cranelift and 18.8% on LLVM. Its fused
runtime call still runs on each catch. [Local exception execution](exception_execution/design.md)
owns the remaining implementation design.

#### Typed constructor arguments (HF-906, 2026-11-21)

The typed-fields profile put 247 of 549 samples (45.0%) in builtin
constructors. The runtime now reads Unicode and OSError positional fields
through the shared constructor shapes in `molt-codegen-abi`. An inline int
that fits target `Py_ssize_t` supplies a Unicode error position directly.
An inline `errno` stays in its integer carrier. Other arguments still use
the constructor's index conversion, subtype selection and validation.
Construction and reinitialization share the same owned Unicode field write.

Release A/B on macOS arm64, base `c697f4276b`, best of three interleaved
instruction counts with byte-identical output to CPython 3.15.2 `-I`.

| Workload | Cranelift base → head | LLVM base → head | CPython |
| --- | ---: | ---: | ---: |
| `bench_exception_typed_fields` | 6,059,043,509 → 5,600,391,766 | 5,962,998,145 → 5,506,312,541 | 1,803,527,940 |
| `bench_exception_heavy` | 7,230,901,779 → 7,231,095,213 | 7,035,802,921 → 7,035,952,058 | 3,879,531,527 |

Typed fields saves 7.6% on Cranelift and 7.7% on LLVM. Constructors still
allocate exceptions, so S3 and the CPython instruction target remain open.

#### Virtual local exceptions (HF-561, 2026-11-28)

A raise its own function catches, of a static base-layout builtin built by
its tag constructor, no longer allocates. `local_raise_transfer/virtualize.rs`
runs in late TIR (after fast-path expansion, before drop insertion) on every
target that lowers final TIR. The raise closes its try region and branches to
a clone of the handler continuation's dominator subtree, passing the
constructor operand instead of the exception. In the clone the exception is
`(class, operand, raise location)`, and its readers answer by CPython's rules:
the clause match folds through the generated builtin hierarchy
(`is_builtin_subclass`, from `runtime/exception_kinds.toml`); `str(e)` of a
class whose str slot is `BaseException_str` is `str(arg)` (`''` for none);
the fused `int(str(e))` is `int(str(arg))`; truth is True and tag tests are
False. `int(str(x))` itself gained a general fast-path arm: an inline int
returns `x` (at most 15 digits, no Python code, exact round trip).

The handled-state publication, the clause body's bracket level and the home
store of `e` are deferred. Before any other reader, any operation that can
raise or run Python, and any heap boxing, the clone builds the exception as the
raise would have (constructor, traceback entry at the raise location, context
chain) and restarts the original handler, which then runs from its start with
the real object. A restart is sound only after replayable operations, and a
value the clone receives must leave every exit alive or be proven immediate by
a tag test on the path, so no finalizer runs while the handled state is
unpublished. A site that fails either rule keeps its eager code;
`MOLT_TIR_TRACE_FUNC` prints why. Generators and coroutines keep their eager
handlers: a suspension inside a handler carries the handled state across
resumes, which a restartable clone cannot model.

Interleaved A/B, release, macOS arm64, `/usr/bin/time -l` instructions
retired, base `02a3c3e838`, three pairs, output identical to CPython:

| Workload | LLVM base -> head | Cranelift base -> head | C (clang -O2) |
| --- | ---: | ---: | ---: |
| `bench_exception_heavy` total | 5,537-5,557 M -> 698-700 M | 5,713-5,734 M -> 848-849 M | - |
| per iteration (startup 78.7 M subtracted) | 2,731 -> 310 | 2,819 -> 385 | 318 |

The remaining cost per iteration is the try's own handled-state push and pop
(250 instructions, I2) and the loop. `repr(e)`, `e.args`, `type(e)` and
`isinstance(e, C)` still materialize: their operations carry the class or the
attribute as a spelled name, so answering them first needs typed forms.

### Stage 6: scalar loops and observation-point locals

Raw `I64` carriers with overflow exits to a boxed loop version; home stores only at observation
points; heap-int frees through a leaf fast path (no edge-visiting cascade for objects without
references). Targets: inline-int loop ≤ 8 instructions per iteration; call loop ≤ 80; attribute
loop ≤ 40; heap-int loop 2,377 → ≤ 400. Closes the loop half of HF-185.

### Stage 7: inlining proven small callees

A TIR inliner inlines `Proven` callees under a size budget. Each exception edge and each
Python-running operation inside the spliced body carries a frame state (the callee's function,
location and bindings) that a cold runtime call turns into frame records, so a traceback through
an inlined call or a fused generator shows both frames: [spliced_frames.md](spliced_frames.md)
owns that design, shared by the inliner and generator fusion. Target: call loop ≤ 12
instructions per iteration (the loop becomes the inline-int loop plus the guard-free call body).

### Projected end state

| row | today | after stage 6 [projection] | vs today | vs CPython |
|---|---:|---:|---:|---:|
| Python call (p8) | 3,623 | 40-80 (≤ 12 after stage 7) | 45-90x (300x) | 11-22x faster |
| `fib` per call | 4,346 | 50-100 | 43-87x | 5-10x faster |
| inline-int loop | 361 | 4-8 | 45-90x | 65-130x faster |
| attribute loop | 1,736 | 20-40 | 43-87x | 15-30x faster |
| method loop | 4,697 | 50-100 | 47-94x | 8-17x faster |
| `struct` (p5) | 27,001 | 250-600 | 45-108x | 4-10x faster |
| raise and catch | 210,274 | 800-1,500 | 140-260x | 1.4-2.5x faster |

These are estimates from the instruction budgets in section 4, not measurements. Each stage's
target above is the gate that tests the estimate.

## 6. Cost

**Compile time.** Stage 1 lowers fewer operations (the 20-operation `add` becomes about 8) and emits
fewer call sites (`fib`: 89 → about 15), so Cranelift does less work; the location table is a
linear pass. Stage 3 adds a binding-class decision per call site from facts the binding flow
already computes, and one native plus one generic entry per function (the generic entry already
exists as the trampoline). Stage 4 adds per-site records (data, not code). The interprocedural
may-raise summary is one bottom-up pass over the call graph. Expected net: compile time falls or
stays flat; each stage measures backend time on `tests/differential/stdlib/re_parity.py` before and
after.

**Code size.** Today a location call costs about 20 bytes per site (two `mov`, `adrp`, `add`, `blr`)
and `add` is 992 bytes for `return a + b`. A location store is 8 bytes, a frame push 16, a pop 4, an
inline guard 12-16, an inline increment about 16 with a shared cold call. Stage 1 shrinks compiled
code; stages 2 and 4 grow call and attribute sites by a few instructions each and remove calls.
The runtime dominates binary size (14.0 MB empty; the compiled code of these programs is under
10 KB), so whole-binary size moves little; deleting `FRAME_STACK` machinery shrinks the runtime.
Gate: no stage may grow the empty-program binary or the median compiled function by more than 2%
without a named, measured trade.

**Must not regress.** The differential corpus on native, LLVM and WASM (exact output, including
traceback text and carets); startup (empty program 192.8M instructions, 0.01 s); peak RSS; signal
latency (J4); recursion-limit behavior (`RecursionError` at the configured limit); free-threaded
refcount correctness; generator and coroutine semantics; C-API frame and exception observation.

## 7. Risks and what I could not verify

- **Not measured:** LLVM (native and wasm32), Linux and x86_64, the JIT. HF-185 records that LLVM
  lowers `call_guarded` to a runtime call, so LLVM is likely worse on calls.
- **Dynamic call counts:** `lldb` could not run a traced process on this host (120 s without
  progress). Runtime calls per unit come from the hot path read in the disassembly plus sample
  shares, not from counted hits. `MOLT_PROFILE=1` counters exist but count only allocation and
  a few entry kinds. The stage gates need a dynamic count that does not depend on a debugger: one
  counter per exported runtime entry point under the existing `MOLT_PROFILE` authority
  (`state/metrics.rs`), reported per benchmark row as runtime calls per unit. Stage 1 should land
  it first, since it is the oracle for "runtime calls in the hot path".
- **Wall times** ran under load 11-13 on 18 cores; instruction and cycle counts are the primary
  evidence. Short CPython runs (0.06-0.09 s) include about 0.01 s of startup.
- **Projections** in section 5 are instruction budgets, not measurements.
- **Frame observation surface.** Stage 1 must find every reader of the frame stack, including
  C-API hooks and satellite crates bound by symbol name (HF-206). The 148-reference census is a
  `grep` lead, not a proof; the closed `FrameRecord` type makes rustc find the rest.
- **`f_locals` of a live optimized frame** shows values at the last observation point. CPython
  3.13 (PEP 667) shows live values through a write-through proxy. Stage 6 must keep homes current
  at every call to unproven code so a callee's `sys._getframe(1).f_locals` sees CPython's values;
  the property test covers it.
- **Global slot arrays** change the module dict representation; `globals()` identity, iteration
  order and `__dict__` mutation must keep CPython semantics. This is the largest semantic risk in
  stage 3.
- **The C-API detour in exceptions** may also affect other builtin types whose slots resolve to
  CPython-ABI descriptors. I did not survey them.
- The `struct` perf-gate row in HF-185 is object construction, not the `struct` module; this study
  measured both.

## 8. Prior art

- CPython 3.12.11 source (`third_party/cpython-3.12`): `_PyInterpreterFrame`
  (`Include/internal/pycore_frame.h:51`), `_PyFrame_PushUnchecked` (`:261`), lazy frame objects
  (`Python/frame.c:_PyFrame_MakeAndSetFrameObject`, `take_ownership`), `CALL_PY_EXACT_ARGS`
  (`Python/bytecodes.c:2761`), `LOAD_ATTR_INSTANCE_VALUE` (`:1808`), `LOAD_GLOBAL_MODULE`
  (`:1365`), `BINARY_OP_ADD_INT` (`:384`), `CHECK_EVAL_BREAKER` (`Python/ceval_macros.h:117`),
  `COMPUTE_EVAL_BREAKER` (`Python/ceval_gil.c:63`), `_Py_EnterRecursivePy` (`Python/ceval.c:627`),
  traceback at error (`Python/ceval.c:924-941`), `get_exception_handler` (`:1267`), exception tables
  (`Objects/exception_handling_notes.txt`, `Python/assemble.c:assemble_exception_table`),
  vectorcall (`Objects/call.c:_PyObject_VectorcallTstate`, `_PyFunction_Vectorcall`), thread state
  (`Include/internal/pycore_pystate.h:_PyThreadState_GET`).
- mypyc: native `CPyDef_` functions with early binding inside a compilation unit, `CPyPy_` wrappers
  for Python callers, tracebacks added on the error path (`CPy_AddTraceback`).
  https://mypyc.readthedocs.io/en/latest/differences_from_python.html
- Cython: `cdef` C functions, `cpdef` dual entries with an override check, traceback frames created
  only when an exception passes (`__Pyx_AddTraceback`).
- Codon: static compilation of Python to LLVM with monomorphized functions and LLVM exception
  handling.
- PyPy: virtualizable frames whose fields live in registers until something forces the frame.
- HotSpot: monomorphic inline caches with an unverified entry point that checks the receiver class,
  `r15_thread`/`rthread` thread register, safepoint polls, stack guard zones.
- V8: hidden classes and inline caches, `kRootRegister`, interrupt checks at loop backedges.
- Wasmtime: `VMContext` passed to every compiled function; `max_wasm_stack`.
- Cranelift: user stack maps for values live across safepoints; `tail` calling convention (not
  needed: Python has no tail-call elimination and tracebacks need every frame).
- PEP 590 (vectorcall), PEP 683 (immortal objects), PEP 703 (biased reference counting), PEP 669
  (instrument only enabled events), PEP 667 (`f_locals` proxy).

## 8a. Rust 1.100: what the toolchain now offers (2026-11-12)

Molt pins Rust 1.100.0 (owner directive 2026-11-12). Three features change
what later stages can do. Each line is a lead, not an implementation:

- `-Cprofile-sample-use` is stable: sample PGO for the runtime from a `perf`/`sample`
  profile of the benchmark corpus, without an instrumented build.
- `extern "custom"` is stable: a function with no Rust calling convention, so the
  runtime-entry trampolines of section 4.2 can be Rust items with naked bodies.
- `wasm32-wasip3` is Tier 2: a component-model WASI target for LLVM's wasm32 output.

### Rust 1.100 Allocator API: candidate sites

1.100 stabilizes `std::alloc::Allocator`, `Box::new_in` and `Vec::with_capacity_in`.
The migration crosses the runtime and every backend, so the integrator designs it
first. These sites hold a hand-written allocator today:

- `runtime/molt-runtime/src/arena.rs:29-130`: `ArenaChunk`/`ScopeArena`, a chunked
  bump arena over `alloc_zeroed`. An `Allocator` impl lets `Vec<T, &ScopeArena>`
  and `Box<T, &ScopeArena>` live in it and drops the raw `alloc` pointer API.
- `runtime/molt-runtime-resource/src/temp_arena.rs:7`: `TempArena`, chunked
  `Vec<Vec<u8>>` storage with tracker charging. The same `Allocator` impl would
  carry the resource-tracker charge that each call site now pairs by hand.
- `runtime/molt-runtime/src/object/backing.rs` (`tracked_vec_box_with_buffer`):
  every object-owned sequence storage (`MoltVec<T>`, one `#[repr(C)]` type for
  generic, int and bool lists alike) charges the tracker for its owner and
  buffer by hand. A tracking allocator makes `Box::new_in` charge and release
  in one place.
- `runtime/molt-runtime/src/object/aux_header.rs:409`: the aux sidecar's raw
  `alloc`, same pattern.
- `runtime/molt-ir/src/tir/blocks.rs:38` (`TirBlock::ops: Vec<TirOp>`) and
  `runtime/molt-ir/src/tir/function.rs:42` (`TirFunction::blocks`): every TIR op and
  block is a separate global-heap allocation. A per-function arena frees a
  function's IR in one release and keeps its ops adjacent.

## 9. Programs and reproduction

Each program prints its result, so a run checks its output against CPython's before its count
counts. `p0` is an empty program (`pass`) for the startup subtraction. The long variants (`q*`)
raise the iteration count to make the per-unit share of startup negligible; `q2b` repeats the
`p2` loop 20 times with `total & 1` folded into `grand`, so `total` stays an inline integer. The
small-N variants (`r*`) run 1,000 and 2,000 iterations for the differential check in section 1.

```python
# p1: fib(30)
def fib(n):
    if n < 2:
        return n
    return fib(n - 1) + fib(n - 2)


def main():
    print(fib(30))


main()


# p2: counted loop (heap int once total passes 47 bits)
def main():
    total = 0
    for i in range(10_000_000):
        total += i
    print(total)


main()


# p3: attribute store and load
class Point:
    def __init__(self, x, y):
        self.x = x
        self.y = y


def main():
    p = Point(1, 2)
    total = 0
    for i in range(5_000_000):
        p.x = i
        total += p.x
    print(total)


main()


# p4: method call
class Counter:
    def __init__(self):
        self.step = 1

    def inc(self, v):
        return v + 1


def main():
    c = Counter()
    total = 0
    for i in range(5_000_000):
        total = c.inc(total)
    print(total)


main()


# p5: constructor and two stores (the perf gate's `struct` row)
class Point:
    def __init__(self, x=0, y=0):
        self.x = x
        self.y = y


def main():
    i = 0
    while i < 1_000_000:
        p = Point(0, 0)
        p.x = i
        p.y = i + 1
        i += 1
    print(i)


main()

# p6: struct.pack
import struct


def main():
    total = 0
    for i in range(1_000_000):
        b = struct.pack("<ii", i, i + 1)
        total += len(b)
    print(total)


main()


# p7: raise and catch (HF-561)
def main():
    total = 0
    for i in range(1_000_000):
        try:
            raise ValueError("x")
        except ValueError:
            total += 1
    print(total)


main()


# p8: module function call
def add(a, b):
    return a + b


def main():
    total = 0
    for i in range(10_000_000):
        total = add(total, i)
    print(total)


main()

# x1: exception __init__ descriptor kinds
print(type(ValueError.__init__))
print(type(BaseException.__init__))
print(type(ValueError.__new__))
print(ValueError.__init__ is BaseException.__init__)
print(type(ValueError("x").__init__))
```

Measurement: build each program with `molt build --build-profile release` (`MOLT_KEEP_SYMBOLS=1`
for the disassembly and sampler) and run it, and `python -B -I -S prog.py` for CPython, under
`/usr/bin/time -l`, which reports instructions retired, cycles and peak RSS on macOS. Record the
median of 5 runs; subtract the empty program's instructions and divide by the unit count. The
anatomy, disassembly and sampler steps are those of section 1. Stage 1 turns `p1`-`p8` into
benchmark rows with the instruction budgets of section 5, on native and WASM, so each stage proves
its budget through the benchmark authority (`tools/PERF_AUTHORITY.md`).

## HF-1081 handler effects

The shared terminal walker and MemorySSA read the same exception edge body.
An unwind passes its payload unchanged. A taken origin publishes its location
when present and calls `RuntimeFn::ExceptionFrameOrigin` with the frame homes
or zero for a frameless site. The ABI effect of that call determines whether
the edge defines a new heap version. The normal continuation keeps its own
version. The linked-entry test checks which calls the Cranelift body emits.

A join can forward a field only when every executable arrival proves the
slot present and agrees on its reaching write. A taken check prevents removal
of an earlier store that it can observe. A later load in the same block cannot
supply a result to a path that skipped it. Registration alone executes no
transfer. Cycles and disagreement retain the memory phi.

### Superseded: the effect-row stack (2026-12-08)

Before the 2026-12-09 ruling, slices 1a-1e built one effect lattice for
every runtime entry and opcode. None landed; the typed exception body above
replaced them. What was tried, for reuse:

- 1a (`be21355fc3`, `cf50d83b42`): `runtime/python_effects.toml` schema 2,
  14 behaviour bits and 14 location classes (42 of 64 bits); each
  `runtime_abi.toml` entry gets `effects = { writes, may }`; an entry without
  a row is TOP; capabilities `read_only` and `will_return` drive LLVM
  `memory(read)` and `willreturn`. Hand-written +503/-207 lines.
- 1c (`be4a2bd3c1`): every operation's effects read as one effect row.
- 1d (`754e6dd756`): a reach bit `reaches_unrooted_storage` separates what
  kind of storage an op touches from whose; `may_access_arbitrary_heap`
  becomes heap and reach; 22 impure opcodes get their own rows;
  `deterministic` forbids `allocates`.
- 1e (`17734e64b9`, findings run): a test that every opcode row covers the
  runtime entries its lowering links. Findings, already in HF-1081: the
  guard does not see bodies that `define_helper` builds, and review found
  three false runtime rows.
- 1b witness op `UnchangedAcrossCall` (`8d62ab2287`): shelved unbuilt. No
  CallRuntime op reaches `mem_gvn` (`pass_manager.rs:560` runs it before
  `checked_int_loops` and `fast_path_expansion` create the only row-narrowed
  calls), and `exception_pending` is already `OpCode::ExceptionPending` with
  `MemRole::None`.

Harvested 2026-12-12 from branches `hf1081-1e-v5` and
`wip/hf1081-unchanged-across-call`.
