# Rust shape review, sheet 1: discovery as one value-flow analysis

Status: accepted with changes, 2026-12-23. A fresh critic read it; its ten changes are in this
version. The solver exists on `lane/discovery-value-flow` as an experiment, and no product reads it.
A fresh review refused its first results; see "The first code". It replaces the demand solver of
HF-938. `rust_compiler_pipeline.md` chose this shape on 2026-11-30 ("one least-fixpoint solve,
Andersen-style points-to, an on-the-fly call graph"). `demand.rs` drifted from it into global
flags and rules. This page returns to it.

## Contract

**In:** the program entry, the pinned sources, the runtime roots, the bodies of native operations and the target.
**Out:** live modules and bodies, call targets, and which cells are exact, each with its first cause.

The page closes two ledger rows. **HF-718**: today the write collector looks at how the receiver is
spelled, so it misses real writes. **HF-872**: a `globals` builtin that is taken as a value hid the
names of a module. Here a write follows the value of its receiver, so spelling has no part in it.

## Finding

**We ported the Python algorithm.** In `molt-discovery`, 18 files (17,053 lines) say in their own
header which Python function, Python module or CPython pass they follow. The port kept the shape:
evaluate each unit under a premise, join, change the premise, and evaluate again.

**The premise rounds cause the width.** On `import functools` (3.15.2, real solver) the first of the
logged passes reaches 28 modules and 645 bodies. Later passes turn global flags on ("some code may
write any module"), and one flag opens every module. The program ends with 388 modules and 11,386
bodies. CPython loads 36 modules. Four rules are each enough alone to keep the result wide. (The pass
log comes from a probe run with star imports of dunder names switched off; that run ends at 384.)

## (a) Values, objects and cells

- **Object:** one per creation site. Kinds are module, class, function, bound method, mapping or
  other container, and native object. Instances share one object per class.
- **Value:** a set of objects, a set of constants, and one "any" bit per constant type. A constant is
  `None`, a bool, an int, a str, or a tuple of constants. This is the only definition. One folding
  table serves branches, names and version tests, so `if TYPE_CHECKING:` is dead.
- **Widening:** an operator that makes a new constant inside a cycle of values gives "any" of that
  type. So `while c: s += '_x'` ends. There is no numeric limit.
- **Cell:** (object, key). An object has one cell per known key and one `rest` cell. A read of key
  `k` gives cell `k` and `rest`. A read of an unknown key gives every cell. A write of an unknown
  key goes to `rest` and ends the exactness of every key of that object only.
- **Missing:** each cell has an `absent` bit, and a read of it may miss. A miss goes on: to the class,
  to `__getattr__`, to the builtins, and to the `raised` cell. The bit is off only with a proof: the
  name is definitely assigned at the end of the module body, no delete reaches the cell, and the
  reader cannot run while that body still runs (the body does not reach the reader through live
  edges). Each of these facts can only turn the bit on, so the solve stays monotone. "Call
  `__getattr__` only if the cell is empty" is not monotone, and we do not use it.
- **Namespace:** `m.__dict__`, `globals()` and `f.__globals__` give a namespace object. It is not
  the module object, but it names the same cells. So `g.get('x')` gives the content of a cell. It
  never gives `g`, and it never gives the module.
- **Open:** a mark `*` in one value. It means "any object that unseen code can read". The set is never
  listed in a value (PIP [11]).

**Escape has one mark.** Unseen code that holds an object can call it, read it and write it. A native that
does less says so in a body, and a body makes edges. So three marks would never differ. "What open
means" has the full rule, with process state.

Unseen code has these inputs and outputs:

- the result and the exception of an open native are `*`;
- a callable object gets `*` for each parameter, and its result and exceptions become readable;
- if the callee is `*`, the arguments escape and the result is `*`;
- a store through `*` puts the stored value in every writable cell;
- a module that the user adds with an include option (`SupportRole::Explicit`) has an unseen caller.
  Its body is live and its module object escapes. The earlier text said that the program
  itself is never open. That was wrong for these modules.

## (b) Effects are edges

Each site adds edges: read(key set), write(key set), delete(key set), call, return, raise.
A callee needs no summary when its body is in the graph. A native operation without a body is `open`:
sound and wide, and the build names it. See "Native code: the end state".

- **Delete** sets `absent` on the cell. It removes no value.
- **A new class:** `x.__class__ = C` adds `C` to the classes of that object. A store to `__bases__` adds
  to the bases. A lookup then uses every class in the set.
- **Implicit calls are slot calls:** `__get__`, `__set__`, `__delete__`, metaclass `__call__`,
  `__prepare__`, `__new__`, `__init__`, `__set_name__`, `__init_subclass__`, `__mro_entries__`,
  `__class_getitem__`, `__instancecheck__` and `__getattr__`.

### Native code: the end state

**Finding.** Whole-function facts about the runtime are too wide to use. I withdraw the hand table and
the generator. The solver reads the *body* of a native operation, at the level of Python objects. An
operation without such a body is open.

**What I measured** (molt-runtime at 746e445d63, dev profile, ARM; LLVM IR of 395 MiB in 25.4 s):

| Question | Answer |
| --- | ---: |
| Exported `molt_*` entries | 2,584 |
| Entries that reach any call through a pointer | 2,437 (94 %) |
| Entries that reach one of the 207 pointer calls that may enter Python | 2,390 (92.5 %) |
| The same, with every reference release removed | 2,370 |
| The same, with exception creation removed too | 2,169 |
| Runtime functions that reach one of the 207 | 10,714 of 21,084 |
| Entries left after I cut the ten busiest functions, one by one | 2,369 |

`list.append` shows why. It can fail to allocate, so it can release an old exception. That can retire a
C extension module, and that calls a pointer. The path is real and useless. The runtime is one knot, so
no analysis of whole functions is narrow, whoever writes the facts.

Limits of this count: I chose the 207 with a filter on symbol names; tables of function pointers and
27,623 calls into other crates are not followed. More paths can exist, so 194 entries that reach
nothing is an upper bound.

**1. End state.** An operation has one body over primitives (AGENTS.md, "Operations"), at two levels:

- **Object level.** Calls of slots, loads and stores of a field or a key, allocation, raise, release.
  The solver reads this level. Each step makes the same edge as in a Python body.
- **Machine level.** Tags, probes, bounds, words. A check compares it with the object level. The solver
  never reads it: a dictionary lookup in machine loads hides the (object, key) cell.

**One source, several products.** A body is written once. It gives the edges for the solver, the
out-of-line entry, the inline code at proven sites, and a program for the differential oracle. I choose
**TIR first**: a Rust function builds a TIR function once, and the result is data that all four read.
The other candidate is restricted Rust that we translate to TIR. That is a second language with its own
compiler, which is the regret of V8 Torque. The cost of TIR first is longer source per body. If the
first three bodies are more than twice as long as their Rust, this choice comes back.

**`flow` is a list per operation.** One operation can load or store, call a slot, and raise. The items
are closed: `load`, `store`, `delete` (object, key), `slot_call`, `call`, `alias(result, operand)`,
`allocate`, `retain`, `release`, `raise`. The primitive set is about 25 to 35 (the critic's judgement):
type of; field load and store; lookup by MRO and version; keyed cell load, store and delete; hash probe
step; slot call; direct and indirect call; argument binding; allocation; retain and release; raise and
pending test; identity; tag and box; frame access.

**Who owns which fact today.** `flow` must not become a second authority.

| Authority | What it says | Boundary |
| --- | --- | --- |
| `python_effects.toml` | 21 effects | The one vocabulary. The mask is derived from `flow` where a body exists. |
| `op_kinds.toml` | `may_call_python`, `may_throw`, `side_effecting` | Become projections of the mask |
| `op_kinds.toml` | `purity` | Keeps "two reads give the same value". No effect says that: `SplicedFrameSlot` cannot throw or call and is still impure |
| `op_kinds.toml` | `operand_ownership`, `container_absorb` | `StoreIndex` already says "stores operand 2". Derived from `store` and `retain` |
| `runtime_abi.toml` | `effects`, 8 rows, read by `call_runtime_facts` and the LLVM declarations | Derived when the entry has a body. A claim until then |
| `runtime_abi.toml` | `runtime_roots`, 23 rows, 26 modules | Stays. It is an import edge of the entry, in every run |
| `manifest.pyi` | `release-observer` | Derived from `release` when the entry has a body |

22 opcodes have a TIR body today. 21 of them have fast arms and a last arm that calls the runtime. That
arm is open unless the types at the site remove it. I have not counted the complete ones.

**2. Effects as Rust types.** Feasible for primitives. Not useful for the whole runtime.

- **Cost of the full split.** 8,016 of 14,906 runtime functions take a token (source count over all
  runtime crates). A "may run Python" token would go to about half of the runtime. After this work
  92.5 % of the entries would still hold it, and that would be correct. We would pay and learn nothing.
- **Withdrawn: the `Leaf` token.** The absence of a token forbids nothing. There are about 60 safe
  `pub extern "C" molt_*` functions, and `from_attached_context` takes a plain `u64`. Any function can
  use them.
- **What the compiler can enforce:** a separate leaf crate that does not depend on the runtime. It
  cannot name a function that runs Python. Machine-level helpers live there. They return a failure or a
  reference to drop as a result, and the body raises or releases.
- **Finalizers.** A release can run `__del__`. That is a property of the *object*, not of the native
  that drops it. The solver makes `__del__` of each live class a root, once. A cycle collection does
  not run inside an allocation; the runtime only requests it for a later safe point.

**3. The slice.** Every native operation starts open. There is no hand row and no list of names. An
operation leaves the open list in one way only: it gets a body. Open means:

- each argument escapes, and the result is `*`;
- **process state** escapes too: the caller's frame and globals, `sys.modules` and the registries. No
  argument reaches these. A run without this part is a diagnostic;
- the `runtime_roots` of the entry are import edges. They hold even when the entry is silent.

**Size of the work.** Not 2,584 bodies. I expect a power law, and perhaps 40 to 100 operations for
functools, re and json (the critic's estimate). OS calls, codecs and numeric kernels stay Rust. The
order is joint module removal first, then executed calls. A body is out of line once and inline only at
proven sites. Code size and compile time are gates: `fast_path_expansion.rs` has 2,739 lines already.

**4. The experiment: a bracket.** Three kinds of run, before any body moves:

1. **All silent.** A native keeps its import edges and does nothing else; its result stays `*`. This
   tests the solver alone. **Limit: 60 modules for functools. Above it, the core is wrong.**
2. **All open.** Reported, not judged. This is the most that natives can cost.
3. **All silent, one entry open at a time.** This gives the cost of each entry alone. Then a greedy
   order: from all open, close the *set* that removes the most modules together.

I first planned to silence one entry at a time from all open. That is wrong. Four causes each keep
today's result wide alone, so each single removal would show about zero.

Silent runs are measurements, never a mode of the product. The number and the names of the operations
that need bodies for the judged run come from run 3, and I write them here before the judged run.

**A cheap check of a flow fact.** An instrumented run records which objects and slots a native touches.
It can refute a false fact. It cannot prove a true one.

**What it deletes.** Nothing by itself. The end state deletes `facts/builtin_shapes.rs` (1,661 lines),
the four effect columns as hand input, and each runtime entry whose operation has a complete body. A
type-only row in the intrinsic manifest goes with its entry. `python_effects.toml` stays: it is the one
vocabulary.

**5. Prior art and regrets.**

- **SpiderMonkey** decides "can this function collect garbage" from a call graph. Each call through a
  pointer counts as yes, so the tree needs annotations by hand for the ones that cannot [18]. We saw
  the same result here, and we stop before the annotations.
- **RPython** has an ordered effect level per call, with "can do anything" at the top [19]. The JIT
  reads the interpreter's own body, and a call that it may not enter stays a call.
- **Truffle** marks a method with `@TruffleBoundary` and the compiler does not look inside [20]. The
  regret is ours to avoid: a boundary is quick to add, and each one is an `open` entry for ever.
- **Koka** infers effects as types; `total` is the empty row [21]. Its lesson is inference: people do
  not write the effects of inner functions. In Rust we cannot infer, so we type only the leaves.
- **Haskell's ST, OCaml 5 effects, Rust keyword generics:** I did not read sources for these today, so
  I claim nothing from them.

## (c) Liveness is derived

A body is live if and only if a call edge from a live body, or a runtime root, reaches it. For
`x.m()`, each object in the value of `x` looks up `m` by its own MRO. An operator, `for`, `with`,
`hash` or `isinstance` is a call of a slot on its operands. A module is live if a live body imports
it or reads its lazy name. `__name__` is exact if its cell holds one string and has no other write.

| Today's rule or loss | In this design |
| --- | --- |
| Any-module writers (36 sites, one flag) | Gone. A write reaches the objects in its receiver. |
| Escaped module object | Gone. It is a module with an escape mark. |
| Unbounded `sys.modules[...]` (HF-900) | A mapping with one cell per live module. A computed read gives values. It writes nothing. |
| Call by name to a class with no instance | Gone. No instance means no object at the receiver. |
| Exposed class, protocol and implied members | Slot calls on objects that arrive. Every member only if the class is marked callable. |
| Star import of dunder names | A copy of the exact cells named by `__all__`, or of all public cells. |
| `needs_spawn` name match | The body of the spawn call. It also writes the child's `__name__`. Until then the call is open. |

**Six things do not fall out of the definition:**

1. `if __name__ == '__main__':` needs predicate edges (SkipFlow): a branch is live only when its
   test may be true.
2. Import order. Cells ignore order, so a name that is written twice is not exact. The SSA of the
   module body stays the owner of order inside one module.
3. Runtime roots and callbacks (`__del__`, `atexit`, signals) need the one typed root table.
4. Caught exceptions need one `raised` cell, filtered by the class in the handler.
5. `pickle.loads` really can call every top-level callable of every live module. Programs that
   reach it stay wide, and the build names the site. GraalVM asks the user to register such names.
   A similar step here is an owner decision, and I do not assume it.

6. `eval` in `namedtuple` (`collections/__init__.py:447`), which `functools.py:520` calls. The source
   text is built from arguments, so this design does not fold it. The owner approved evaluation at
   build time for constant source on 2026-12-22, but it does not exist yet. Until then the site is a
   **named open cause**: the result is `*`, and the namespace dict escapes. That dict
   holds only strings, an empty `__builtins__` and `tuple.__new__`, so the opening is small. All
   named tuples come from one `type(...)` site, so they are one class object here. This is sound. It
   loses the field names and the exact `__module__` of each.

## (d) Bound against measurement

Counts are from the pinned 3.15.2 source. Sizes are derived, not measured.

| | functools set (12 modules) | Lib without tests (612 modules) |
| --- | ---: | ---: |
| Source | 0.33 MB | 11.6 MB |
| Functions / classes / displays | 828 / 91 / 440 | 15,651 / 2,559 / 14,684 |
| Objects, and bytes for one dense row | 1,462, 184 B | 36,065, 4,512 B |
| Value nodes before copy cycles are merged | 13,226 | 388,572 |
| Dense state | 2.4 MB | 1.75 GB |

**The 30 MB bound does not cover this state.** It is right for a function-by-function closure
(15,522 rows of 243 words). A set per value is larger. For functools, dense rows are enough. For all
of Lib we must merge copy cycles, share equal sets, and use a dense row only when it is smaller than
a sorted list. An object crosses an edge once. The unknown is the number of load and store edges
that appear during the solve; the experiment counts them.

**Dense rows alone are not enough above the narrow set.** The 88-module program has 57 Python files,
5,746 objects (720 B per row) and at most 69,905 expression and name nodes. That is 50 MB, the full
limit of the experiment. So the solver uses sparse chunks from the start.

**Measured** for `import functools`: molt-linux ARM, lane head `32567c16c8`, two runs. The module
graph takes 41.3 and 39.4 s for 388 modules. The first run splits as follows:

| Part | Time | What it is |
| --- | ---: | --- |
| Read, parse, bind | 0.23 s | 388 sources, each read and parsed once |
| Propagation | 25.67 s | 156 demand rounds in 31 settling passes, 64,296 unit visits |
| Body evaluation | 8.77 s | 33,751 evaluations of units under a premise |
| Local and initializer solves | 1.10 s, 0.85 s | 973 local solves |
| Namespace writers, lowering plans | 1.89 s, 1.17 s | 8 namespace passes, 2 plans |

Propagation costs 399 us per unit visit. The donor walk below costs 1.8 us per body. The solver also
joined names 8,581,133 times, although all module tables together hold 276,819 names. At the donor's
rate the 11,386 bodies of this program take about 20 ms, so **the solve is about 1,800 times over that
floor**. The floor is derived: the donor ran other programs and carries no sets. The input is not the cost: parsing is 0.3% of the time. Peak memory was
4.26 GiB in an earlier run of the same program, against 2.4 MB of dense state for the narrow set.

**Milliseconds are possible, and we measured them once.** The unlanded donor `d83a75aabc` walks
3,464 bodies in 116 modules in 6.25 ms, with no value sets. `9922fa7148` stores edge lists per pinned
source: 24 MB mapped, 1.59 ms on reuse, 23.4 ms to publish cold. No product uses either.

## (e) The Rust representation

- **Ids.** A `u32` newtype for each of module, scope, body, value, object, cell and site, dense per
  build. Today a value is `(ModuleId, SourceKey)`: a `usize` and a source range of four `u32` and a
  kind, hashed at each step. A source position is for messages only, in a side column.
- **Stored edges.** One extent per source: columns of `u32` for copy, load, store, call and import
  edges, relative to the module. Loading is a map and a base offset. Nothing is parsed or cloned.
- **Solver state.** Struct of arrays: `parent[]` for merged cycles, `set[]` as an id into an arena of
  shared sets, `delta[]`. No `Box`, `Arc` or `HashMap` per node. The only hash tables are the set
  interner and the (object, key) cell table, both open-addressed over integers.
- **Sets.** Sparse chunks of bits. Send only the new objects of a set (difference propagation). Share
  a set in the interner only after it stops growing.
- **Cycles.** Merge copy cycles before the first pass. Loads and calls make new cycles during the
  solve, so also detect them online: when an edge moves nothing between two equal sets, look for a
  cycle there (lazy cycle detection [14]).
- **Hubs we expect:** `type.__call__`, a shared `self`, `**kwargs`, `rest` cells, decorator wrappers
  and the open mark.
- **Names.** Interned once per source (`LocalSymbol`) and relocated once per build (`Symbol`). Both
  types exist and stay. No string is a key after load.
- **Rounds.** None. Constants, branches, reach and sets grow in one fixed point.
- **Edits.** Dense ids and merged cycles cannot be taken back. So the first version has two paths. An
  unchanged build reuses the whole result by one key over all inputs. An edit solves again from the
  stored extents. A finer method needs a measurement that shows the need.
- **Threads.** Extents are built in parallel per source. The solve starts with one thread. More need
  a measurement first.

Today `closed_world/program/demand.rs` has 81 lines that name a map or set type, and
`transfer/mod.rs` has 60.

## (e, files) What stays and what goes (main 8ee3ed3195, total 53,916 lines with tests)

| Files | Lines | Decision |
| --- | ---: | --- |
| `closed_world/program.rs`, `program/*` | 10,205 | Delete. The solver replaces them. |
| `closed_world/transfer/*` | 10,200 | Delete. An emitter writes edges once per body, with no premise. |
| `scan`, `premise`, `partitions`, `exports`, `regions`, `deferred`, `incidences` | 4,627 | Delete. |
| `facts/truth.rs`, `facts/result.rs` | 2,578 | Delete. A value holds a set and a finite constant. |
| `namespace_summary.rs`, `namespace_graph.rs` | 4,611 | Delete. Writes are edges. |
| **Sum to delete** | **32,221** | I do not know the size of the replacement. |
| `tree`, `lower`, `canonical`, `lexical`, `symbol`, `string_set`, `cfg`, `ssa`, `scope`, `resolved`, `table` | 8,676 | Keep. They depend on the source only. |
| `facts/builtin_shapes.rs`, catalogs, `module_names`, `symtable`, `admission`, `filesystem` | rest | Keep for now. Builtin shapes go when the operations have TIR bodies. |

- Outside the crate, `owner_scans/program/filesystem/namespace.rs` (570 lines) goes too.
- Every Must row stays as the oracle.
- **The bound on two analyses.** The Python front end gets nothing new. The new solver is a test that
  no product reads, then it feeds the Rust lowering only. The commit that makes the Rust route the
  only route also deletes the 32,221 lines. If the experiment is refuted, the commit that reports it
  deletes the new solver.
## (f) Prior art, and where we differ

| | GraalVM Native Image | Doop (Datalog) | RPython annotator | We take |
| --- | --- | --- | --- | --- |
| Heap and fields | A set of types per flow; one flow per field [1, 2] | Allocation site; field per base object [3] | One `ClassDef` per class; one annotation per attribute, with its readers [4] | Allocation site for modules, classes, functions and mappings (Doop). One object per class for instances (RPython). |
| Dictionary contents | A Java map is library code (my inference) | The same (my inference); one cell for all array indexes [3] | One key cell and one value cell per dict; no per-key content [5] | One cell per finite key, plus `rest`. |
| Dynamic dispatch | Receiver types; a saturated call shares its callees [1, 6] | Receiver objects build the call graph during the solve [3] | A set of known functions; methods filtered by class [4] | Receiver objects, during the solve. |
| Reflection, unknown callers | Constant names found; others registered, or an error at run time [7]; reachability callbacks [8] | String analysis for reflection [9] | Not allowed; module globals are constants [10] | Finite string sets. Then `*` with a named site. Never a silent gap. |

**We differ because a Python module is a mutable object.** Java static fields have no dictionary
view, and RPython forbids a changed global. Here `m.x`, `globals()['x']`, `setattr(m, n, v)`, an
import and `sys.modules` all reach the same cell. So modules get object identity and keyed cells.
An import is a call that runs a body, and it also writes cells.

- **Used:** Andersen inclusion without call contexts. VTA for calls by name. RTA is not enough: it
  asks only if an instance exists somewhere. PIP [11] marks what outside code can reach without
  listing it, and reports a solver about 15 times faster; the open mark is that idea. SkipFlow [12] gives
  predicate edges, with 9% fewer reachable methods on average.
- **Rejected:** saturation [6]. Its limit is a fixed number (20 by default, from a secondary
  source). Design 78 refuses fixed limits, and a saturated value is again a global answer. Set
  sharing must control the cost. If it cannot, this decision comes back. Defensive analysis [13]
  gives no answer for an open value, but discovery must include that code.
- **Donors:** `9922fa7148` for the stored extents and `e733382f7a` for packed edges by row id.
  `d83a75aabc` for the walk: it is the lower bound on time, and it has no value sets, so it cannot
  answer who writes a module. `2d5665aea0` (`ClassReach`) for its construction and inherited-factory
  tests; its class-wide eligibility is RTA.
- **Tried before:** on 2026-12-18 a value-set solve was stopped in favour of the linear walk. It ran
  224.8 s on a larger program, and one queue took 136.4 s of that. So value sets alone are no answer.
  The time limit below is a refutation, not a target.

## (g) One experiment

**Order.** The bracket first, then the first bodies, then the judged run. There is no summary file.

**Programs.** The solver is a test beside the old one. It reads the real tables and stored edges.

1. `import functools, re, json` in one program, and each of the three alone.
2. Six small programs from the critic: a `from a import flag` that fails inside an import cycle; a
   `__getattr__` that imports; `del B.m` that uncovers `A.m`; `x.__class__ = C`; a string that grows
   in a loop; `if TYPE_CHECKING:`.
3. Four programs that main gets wrong today: `globals().get('flag')` after a store; a class body that
   reads such a flag; a changed `__package__` before `from . import y`; a changed module name that is
   then passed to a call. They are Must rows and differentials.
4. A callback passed to an open native.
5. The bracket of "Native code: the end state" on program 1.

**Output.** Modules, bodies, solve time after load and peak memory. Edges for copy, load, store and
call that the solve made. Objects that escaped, cycles found online, words joined, and the ten
largest sets with the site of each.

**Pass limits, fixed before the run.** The 60-module limit judges two runs: all silent, and the run after
the first bodies. The all-open run is a measurement. My guess for it was 80 to 88 modules for
functools. That is refuted: it gave 437.

**Prediction for functools: 40 modules, solved in less than 10 ms after load.** With every rule
switched off the current solver gives 88 modules and 624 bodies.

**Prediction for the three together (GUESS): 80 modules in less than 50 ms.** CPython loads 49. This program
is wider for a real reason: `re/_parser.py` can call `warnings.warn`, and `warnings` uses `linecache`
to format a message, which uses `tokenize`. This number is a guess with a reason, not a derived bound.

**The basis of 40.** CPython has 36 modules, and 28 are among the 88. The other 8 are not a loss:

- `__main__` is the program, under another name in our plan;
- `collections.abc` is a second name for `_collections_abc`;
- `encodings`, `encodings.aliases`, `encodings.utf_8`, `_signal`, `time` and `zipimport` belong to
  the start of the interpreter. Molt starts in Rust and does not run them.

The other 60 form one import knot (`warnings`, `re`, `inspect`, `typing`, `ast`). Eight of the 28
enter it:

- `_collections_abc`, `codecs`, `collections`, `functools` and `linecache` enter it only in function
  bodies or lazy imports that this program does not run;
- `abc` enters it by `_py_abc`, in an `except ImportError` arm. The names that it imports are all in
  `_abc`, so the read cannot miss and the arm is dead. This needs a body for the intrinsic lookup;
- `_frozen_importlib` and `_frozen_importlib_external` are hand facades that call
  `__import__("importlib.machinery")`. This edge is real until the approved deletion of the facades.
  It brings the `importlib` modules, and they are in the 40.

**The design is refuted if:**
- one module or body that CPython enters is not live, or one Must row is missed. This is the lower
  limit; there is no lower number. CPython enters 152 bodies for this import. I check the 86 outside
  its Python importer. One of these is the text of the `eval` above. The 66 importer bodies are in
  the table below;
- the result for functools is above 60 modules, with the extra ones reported apart. At 88 or more it
  adds nothing to the switches;
- the solve needs more than 100 ms or 50 MB for functools.

| Importer bodies of CPython | Count | What Molt does in their place |
| --- | ---: | --- |
| Locks (`_ModuleLock`, `_BlockingOnManager`, `_ImportLockContext`, `KeyedRef`) | 14 | `run_init_transaction` in `module_table.rs` |
| Load steps (`_find_and_load`, `_load_unlocked`, `module_from_spec`, ...) | 10 | `molt_module_ensure`, then `dispatch_module_body` |
| `ModuleSpec`, `spec_from_loader`, `spec_from_file_location` | 5 | `compiled_module_spec`, from the row of the module table |
| `_handle_fromlist` | 1 | `molt_module_import_from` |
| `BuiltinImporter`, `FrozenImporter`, `_requires_builtin` | 9 | A row of the module table, made at build time |
| Path finder, file loaders and path helpers | 27 | The same row. The build finds and compiles the source. |

These 66 must still match in one thing: **the set of modules that they load**. Discovery gives the rows
of the table, so a module that CPython loads and we do not find is a miss, as above.

A refuted run is reported as refuted. I do not tune it. A fresh reviewer reads the code before the
result counts. The likely way to miss 40 is `linecache`: if a runtime root keeps `updatecache` live,
`tokenize`, `re` and `warnings` come back. Before any deletion the solver runs once on all of Lib.

### Open wrong results of the current solver

A fresh reviewer found these on `lane/initializer-store-any`. They stay open there. We do not patch
them in the current solver. The new solver has no premise, so it has no reader that can forget to ask.
Each row closes when its program passes on the new solver.

| Reader (under `closed_world/`) | What it forgets |
| --- | --- |
| `transfer/call_shapes.rs:492-530`, `current_globals_item` | A store that the initializer makes through `globals()` |
| `transfer/mod.rs:2941-3001`, `__package__` of a relative import | The same store |
| `transfer/creation.rs:242-298` and `677-745`: `bound_class`, `bound_entry`, `module_may_bind`, `exported_classes`; `header_class` at `205` | The same store; the old class comes back |
| `transfer/values.rs:1253-1275` | The same store |
| `premise.rs:294-297`, `replaced_hooks` | `None` means "not stated", but reads as "not replaced"; the owner-scan path (`owner_scans/mod.rs:592-598`) never states it |
| `namespace_graph.rs`, `premise` and the `ComputedMemberStore` arm of `add` | A store of a computed name on a receiver it cannot name: `def put(t): setattr(t, input(), 1)`, then `put(victim)`. It joins only the stores with a known name to the names that others write into `victim` |

The last row is HF-1508: read on main b2a1de724c on 2026-12-25, not run. `verified_namespace_premises.md`
puts a module object handed to a generic writer outside the contract, so the owner decides first whether it is a defect.
`lane/discovery-cut` tried a repair. That lane also found routes that a flow of modules must follow. Main was not
checked for them, so they are cases for the new solver's tests, not known defects. In each one `m` is a module, and code
stores on it or calls it at the far end.

- Inside another object: `put([m])`, a default `def f(t=[m])`, `use(*[m])`, `yield m`, `yield from`, `g.send(m)`.
- Out of a globals mapping: `globals().get('m')`, `globals()[input()]`, `dict(globals())['m']`,
  `for v in list(globals().values())`, `f.__globals__['m']`, `getattr(f, '__globals__')['m']`.
- Writes through `f.__globals__`: `.update(...)`, `g |= {...}`, `.setdefault`, a saved `.__setitem__` or `.update`,
  `dict.__setitem__(f.__globals__, ...)`.
- A module that another module imports: `holder.held.load()`, `getattr(holder, input()).load()`.

### The first code, and what the review changed

**The first numbers do not count.** At `8cd05fa3b5` the all-silent run gave functools 25 modules and 44
bodies. This page says that a correct result has 28 of CPython's modules and 86 of its bodies. So the
run was too small, and I read it as narrow. The cause was silent arms: 13 places dropped an object that
no rule covered, and an empty value stopped both arms of a branch.

**The rules that came from this:**

1. An operation without a rule goes to one function. Unseen code gets the operands and the result is `*`.
2. Each run compares its modules and bodies with the ones that CPython enters, by name. No size counts
   before that comparison passes.
3. A silent run is not sound, so it is never a result. It tests the core only.
4. A module without source here is native or absent. Its name binds `*`, not nothing.
5. The report lists each live test of a value without an object.

**What the slice leaves out.** Each row is wider than the page. The last two are narrower and are open defects:

| The page says | The slice does |
| --- | --- |
| An `absent` bit for each cell | No bit. A read always goes on to the next place. See [the failed type lookup](#a-failed-type-lookup-opens-the-image-hf-1445-2026-12-31). |
| A handler filters `raised` by class | Every handler gets every raised value. |
| A folding table for constants | Comparison, `is` and truth of constants. Other operators give an unknown constant. |
| Constant tuples | A tuple is a container with one cell for all parts. |
| A write by a native through `f_locals` | Not modelled. The names of a caller are held when a native is open. |
| A metaclass with its own `mro()` | Not modelled. `super()` uses the computed order. |

`atexit` and signal handlers need no root in the slice: a function reaches them only as an argument of
an open native, and that makes it live.

**Which operations are object level.** For the five that the silent run missed:

| Operation | Body over primitives | Level |
| --- | --- | --- |
| `classmethod`, `staticmethod` | Allocate; store the function; `__get__` binds the class, or gives the function | Object |
| `property` | Allocate; store three functions; each access is one call | Object |
| `super` | Lookup by MRO after a class; bind | Object |
| `isinstance`, `issubclass` | One slot call, `__instancecheck__` or `__subclasscheck__`; the default gives a bool | Object |
| `partial` | Allocate; store; one call with joined arguments. `functools.py:369` has it in Python | Object |

None of the five needs a machine-level body for the solver.

### What "open" means

A fresh critic read the first text of this section. Three of its claims were wrong, and they are gone:
the split of open values into seen and made objects (it gains nothing: each open value is in the last
row), the "smallest sound set", and result types taken from annotations.

**The invariant.** Open has three sources only:

1. the result or the exception of an operation without a body;
2. an argument from a caller that we do not see;
3. a named open site: `eval`, or a module without source here.

It spreads only through the external object `U`. An operation with a complete body removes its own
source. With no source, `U` is empty. `getattr` with an unknown *name* is wide, not open: it reads
every cell of an object that we know.

**`U` is one object with cells, not a flag** (a most-general client). Its summary nodes are:

| Node | Holds |
| --- | --- |
| `arg(slot, position or keyword)` | What unseen code gets when seen code calls that slot of an open value |
| `result` | What open calls, reads and exceptions give |
| `load(key)`, `store(key)` | What is read from, or written to, a cell of an open value |

A member joins `U` once, and its slots link to the nodes once. So the edges are calls plus members,
never calls times members. Membership is one bit. A value holds `U`, and never the list behind it. Seen
code still filters by operation: a call of an open value needs `__call__`, not every method.

**What joins `U` when one object joins:**

- a container, module or instance: the content of each cell, now and later;
- a bound method: `__self__` and `__func__`;
- a class: its bases and metaclass, one instance of it, `__init__`, `__new__` and
  `__init_subclass__` with open arguments;
- a function: its defaults, its result and its exceptions; each parameter is open;
- a generator or coroutine: what it yields and returns. A resume sends or throws an open value;
- a function or an exception with a traceback: process state, as below.

**Implicit calls count.** `native_int() + Obj()` runs `Obj.__radd__` with an open argument.
`setattr(o, 'x', v)` can run a property setter, `__set__` or `__setattr__`. A body for `setattr` is
the full attribute store, not one cell.

**Process state is included.** Unseen code can read `cb.__globals__`, a closure cell, a frame of a
traceback and `sys.modules`. Nothing proves that a native does not. So the sound rule holds the globals
and closure of each function in `U`, the caller's frame and the module registry. The line "no mark
passes through `__globals__`" is withdrawn. A run without process state is a diagnostic. It shows the
price, and it is not a result.

**A result type counts only if something enforces it.** The annotation in `manifest.pyi` is a claim, and
three are false: the borrowed getters say `-> int` and return an element (`:5754-5756`). I counted all
2,386 entries at `7d64dd95fa`:

| Annotated result | Entries | Rust return type |
| --- | ---: | --- |
| `None`, `int`, `bool`, `str`, `bytes`, `float` | 915 | `u64`: enforces nothing |
| `int` | 6 | `i64` or `u32`: a machine number |
| `bytes` | 2 | My scan did not find the function |

So result types close nothing today. They need a Rust return type that only the right constructor can
make, or a check in the generated wrapper. Each entry earns that alone. A type covers the result only:
`molt_weakref_register(...)` gives a bool and still keeps its callback, and its exception is open. A
subclass also breaks an inexact type: `class S(str)` can define `__hash__`. The builtins have no type
column, so `getattr` and `object.__new__` need bodies, and those come first.

**The arms, fixed before the run.** My earlier guess for all open, 80 to 88 modules for functools, is
**refuted**: the core at `8cd05fa3b5` gave 437.

| Arm | Sound | Prediction for functools |
| --- | --- | --- |
| (a) All open, with process state | Yes | 500 to 580 modules |
| (b) All open, without process state | No | 430 to 480 |
| (c) As (a), with enforced result types | Yes | As (a): six entries change nothing |
| (d) As (a), but each native result is an unknown constant | No | 150 to 300 |

**How (d) can refute the rule.** Above 60 modules, the escape rule itself is too wide, and bodies that fix
only results cannot save it. Below 60 with (a) wide, the results and the missing bodies are at fault. I
expect the first: one class that goes to `isinstance` makes all its methods live. One module or body that
CPython enters and arm (a) or (c) misses refutes soundness, at any size.

### What the sound core gives, and where the width comes from

Measured on molt-linux ARM at `b84c12fcc3`. The sound arm (a) has 387 modules and 11,053 bodies for functools,
re and json, in 1.7 to 1.9 s, and misses nothing that CPython enters. So it is **sound and refuted on size,
time and memory**.

**Correction.** Earlier pages gave 476 modules and 13,160 bodies. My search path held the repository's `src`,
and `site` imports `sitecustomize`. That brought in 90 modules, most of them Molt's own.

**Why one edge is enough.** 314 of 391 modules form one import cycle. With imports at module level only, the
largest cycle has 4 modules. The block comes from imports in function bodies, in branches and in lazy
statements. For a program that uses `re`, 40 edges leave the set that CPython loads, and 18 of them each
admit all 388 modules alone. Cuts of single edges cannot work. Which bodies run decides the result.

**The library solved once.** All of Lib is 761 modules and 3 s. A small program then adds 1.3 to 3.3 ms, and
gives the same modules and bodies as a solve from nothing. So time is a matter of reuse. Width is a matter
of binary size. A walk from the entry reaches 5 modules for hello and 388 for the programs that import.

### Initializers run at build time (the first experiment, unsound)

Most objects that leak are made while modules initialize: `enum.property` getters, registries, class
dicts. After initialization they are concrete. So I imported each module in CPython 3.15.2 with `-I -S`,
walked the objects of the loaded modules, and gave the solver one object per real object. The solver then
ran no initializer of these modules.

Each cell is wrong bodies / wrong modules. **This arm has seen code only and is not sound; it ranks rules.**
The middle column was cut at 15 s.

| Root | From nothing | From the heap | All modules | ms |
| --- | --- | --- | --- | --- |
| `import re` | 645 / 61 | 2 / 2 | 36 | not timed |
| `import json` | 624 / 61 | 2 / 2 | 41 | not timed |
| a program that uses re | 619 / 58 | 98 / 13 | 52 | 14.4 |
| a program that uses json | 635 / 58 | 11 / 1 | 42 | 3.6 |
| a program that uses functools | 662 / 64 | 1 / 1 | 30 | 2.4 |

A bare import has almost no code left to run, so the first two rows say little. The programs miss 7, 1 and 7
bodies that CPython runs, because natives do not call their arguments in this arm.

**What it does not do.** The sound arm with the same heap keeps 386 to 387 modules. Unseen code holds each
function of each loaded module, and the heap does not change that.

### Sound build-time initialization (shelved 2026-12-23; no code)

**A fresh critic refused this sheet, and it is shelved.** The text below stays as the record. Three faults are in
its contract, each with a program that CPython 3.15.2 confirms:

1. **The final heap is not the heap that an initializer sees.** `enum.py` sets `Enum = None` and tests
   `if Enum is not None` while it creates `Enum`. The final heap says that the test is always true. In the first slice
   the program still runs this code, so the other arm would be missing.
2. **An initializer can run twice.** After `del sys.modules["json.scanner"]` a second import runs it again, with the
   `re.compile` that the program put there. So "the initializer that imports the module first" protects nothing.
3. **The read set misses what is not there.** `sys.modules["_json"] = None` selects `py_make_scanner`: a failed import
   is a read. `sys.set_lazy_imports_filter` runs user code inside the initializer of `collections`.

**It reopens only if a new sheet meets all eight conditions:**

1. The seed holds each value that each cell ever held, and each branch and call target taken.
2. No exemption for a store "after the import", unless the initializer is proved to run once.
3. The read set also holds failed lookups, enumerations, MRO reads, import hooks, the lazy-import mode and filter, the
   warning filters and the trace hooks.
4. The guard of section 5 is transitive over the modules that a seed read. A check at run time cannot replace it:
   the missing body is not in the binary.
5. The compiled initializer runs, in a closed child process, with each namespace access logged. The reference
   interpreter does not cover enough. CPython stays the oracle.
6. Refusal without replay stays. The new sheet states how many real programs lose, since argparse imports `os`.
7. A measurement shows that width costs the product something. Bytes per body come first.
8. The key also holds CPU features, optimization level, runtime features, the digests of the C providers, the
   patches, the compiler and the solver, the lazy-import mode and the failed lookups.

**Finding.** Seeds are necessary and not enough. After them, functools needs 14 complete native bodies, json 24
to 32
and re 109 to 145. With a sound start and no complete native body, the sound arm stays at 386 to 387 modules.
This sheet alone moves no acceptance number.

**The new charge.** The solver starts from the heap after the initializers. A held function now also opens its
module globals. No arm here has a path to the registry, a frame or the heap, so each count is a lower bound for the
sound start.

| Program | All natives given | Natives | Each makes it wide alone | Given until it is narrow |
| --- | --- | ---: | ---: | --- |
| functools | 30 modules / 22 bodies | 125 | 14 | 14 |
| json | 42 / 31 | 143 | 24 | 32 |
| re | 52 / 170 | 259 | 109 | 145 |

"Given" means the best case: the native keeps nothing and returns a constant. A true body can keep more, as
`getattr`
does with an unknown name. "Wide" is over 60 modules. The fourth column is a lower bound for the natives that need
a body, and the last is one order that works, so an upper bound for this arm. Together the three programs name
119 and 153 different natives. The earlier table, without the edge from a function to its globals, had 5 for
functools. That number was too low.

#### 1. The contract

The Lib is sealed: fixed sources, fixed target. The toolchain runs each initializer once and records two things.

- **The heap after it.** One abstract object per real object, with its class, cells and identity.
- **The bodies that it entered.**

**First slice: a seed for the analysis only.** The solver starts from the heap, adds the entered bodies as live, and
does not analyse the initializer. The program still runs its initializers at each start, as today. So no value
is baked into a program. A wrong seed can still leave out a body that the program needs, so the traps stay
strict. **Later slice: the image.** The objects themselves ship as
data, for the startup cost of HF-673. It needs all of section 3; the first slice needs only that the initializer
takes the same path and builds the same graph.

#### 2. What is trapped

**A trap means refuse, always.** The module keeps its initializer and the solver analyses it from its source. There
is no record and replay: a replayed value is a claim about a machine that we have not seen.

| Trap | Found in the initializers of the library |
| --- | --- |
| File, directory, dynamic library | `sysconfig`, `ctypes`, `ctypes.util`, `zoneinfo._tzpath`, `pydoc`, `_ios_support` |
| Environment, argv, `sys.path`, `sys.flags`, prefixes, standard streams | 23 files read one as an attribute |
| Clock, time zone, locale | `logging` (start time), `_strptime` |
| Entropy | `random`, `multiprocessing.process` |
| Process and thread | `subprocess` (`getpid`), `threading`, `multiprocessing.process` |
| Kernel objects | `subprocess` and `selectors` (`kqueue`) |
| A hook registered with the process | `random`, `threading`, `logging`, `asyncio.events` (fork), `logging` and `rlcompleter` (exit) |
| Network | none seen |
| An address: `id`, the default `repr`, an identity hash | `ctypes` keeps function addresses |
| **The order of a set** | `tokenize` joins a set of strings into a pattern |
| Any native without a stated effect | default |

The set order is a trap that no list of effects names. `tokenize.StringPrefix` is a different string for hash
seeds 0,
1 and 2. A build would freeze one of them.

**Coverage.** I hooked the native calls of 344 initialized modules in CPython 3.15.2 on macOS. 19 read the
machine, 9
register a hook or warn, 23 in all. If each module that imports a refused one is refused too, 141 of 344 fall
and 203
stay. functools, re, json, enum, typing, dataclasses, datetime and decimal stay. **argparse, pathlib, inspect and
asyncio fall**, and `os` is the main cause: without `os` in the refused set 73 fall. The hook does not see attribute
reads or the order of sets, so 141 is a lower bound, and one host is not the target.

**A general way to win `os` back, not in this slice.** `os` only *stores* the encoding of the file system and the
environment. A *late cell* is a trapped value that is stored and never tested, compared or passed on. The seed keeps
the cell with the type of the value and an open content. A test on a late cell refuses the module.

#### 3. What makes a seed wrong at run time

- **The target is not the host.** `sre.h` defines `MAXREPEAT` and `MAXGROUPS` by the size of `size_t`, so `re`
  itself
  has other constants on wasm32. `collections` reads `sys.maxsize`. 58 files test a target fact at their top level;
  `sys.platform` is in 33.
- **Launch facts.** Hash seed, `sys.flags`, `-O`, warning options, paths, environment. None may be read: they trap.
- **The other modules.** I imported 277 modules in alphabetical order, in reverse order, and each alone. With a
  fixed
  hash seed, 14 differ between the two orders, 4 of which differ between any two runs. 40 differ between alone and
  after all others. They are caches (`re._cache`, `linecache`), tables that others fill (`copyreg.dispatch_table`),
  and packages that receive a child as an attribute.

**So a seed has two parts:** the objects that the module made, and an ordered list of writes to objects of other
modules. The solver takes the union of both over the modules it keeps. It only adds, so order does not matter to the
analysis. The image would need the order, and that is one more reason to hold it back. A module that *reads* a cell
that another module's write can change is refused, unless each possible value was evaluated.

**Import cycles.** 314 of 391 modules are in one cycle. A module is evaluated by a plain import of it in a new
process. A module that another entry point finds half initialized takes another path. The read set of section 5
finds
this, because the registry entry is a cell that the import reads.

**The key.** Source digest of the module and of each module that it read, Python version, target triple, runtime
digest, evaluator digest, schema. The seed names no host fact. A second evaluation under another hash seed, another
directory and another environment must give the same bytes, or the build of the toolchain fails.

#### 4. Who runs the initializers

**Not CPython, and not the user's build.** The Lib is sealed, so seeds are a toolchain artifact, as the stdlib plan
says for summaries. The toolchain build runs them **on the target**: a native cell for a native triple, a Wasm
engine
for wasm32. Then the host never answers for the target.

| Executor | What exists | Verdict |
| --- | --- | --- |
| TIR reference interpreter on the target's runtime | `tir_reference.rs`, test only. It sees each operation and each call, so it is the one place for traps. On 2026-12-14 it judged 10 of 3,472 programs; I did not measure it again | The executor |
| The compiled initializer on the target | Native and Wasm backends. It sees a trap only where a native reports one | The independent check: both heaps must be equal |
| The JIT tier | macOS arm64 only | No: one host |
| CPython 3.15.2 | The heaps of this page | Oracle in tests, never a source of seeds |

**What is missing.** Molt does not import functools today: it stops at the `eval` in `namedtuple`. 48 of 280 modules
call `eval` at import, 224 calls. The evaluator needs the front end for a source that it holds as a value, and each
new function needs a body in the tables of the solver. `require_operation` guards 51 call sites, for
capabilities. It does
not cover reads such as the file system encoding. So the default for a native is a trap, and the effect rows of
`python_effects.toml` lift it.

#### 5. Reuse stays monotone

The evaluator records each cell that an initializer **read** and did not make. The seed holds only if these cells
have the same value when the program first imports the module.

- **A write after the import** is an ordinary store. The solver adds it to the seeded cell. Nothing is invalid.
- **A write that can come before the import** (`builtins.len = f`, a patched class, an entry in `sys.modules`, a
  changed `sys.path`) and that hits a read cell breaks the seed. The solver then also analyses the initializer from
  its source. It keeps the seeded objects, so facts are only added.
- **"Before" is not proved in this slice.** Each live store to a read cell counts as before, unless the store is in
  an initializer that imports the module first.
- **The risk:** an open value that holds `builtins` can write each name in it, and each seed reads `builtins`. Then
  one open native loses every seed. The experiment counts this first. If it happens, the bodies of section 6 are a
  condition for the seeds, not a later gain.
- A program that replaces a module of the sealed Lib by a file of its own has another key and gets no seed.

#### 6. What the solver may assume about natives

Nothing new. A native that ran at build time was concrete for *those* arguments. At run time it is open again
until it
has a complete body. The table above gives the work: 14 natives decide functools, and most are reads of one field
(`type.__name__`, `function.__module__`). For re, most are operators on `int` and `list`, reached because one
operand
is open. The order of the bodies comes from this table, after a run with the true roots.

#### 7. Regrets of others

- **GraalVM Native Image** narrowed its rule release by release. Version 23.0 made
  `--initialize-at-build-time` without a list an error. Version 24.0 made the strict image heap the default, and an
  object of an unlisted class in the image became an error. Version 25 has an option that moves most of the JDK back
  to run time [24]. A Windows image printed the same `SecureRandom` values in each run, because the seed was in the
  image [25]. **Taken:** refuse by default, no list that a user writes, entropy traps.
- **V8** put hash tables in the snapshot, so a Node release had one fixed hash seed and the defence against
    hash flooding was gone. The defence was turned off and on several times. V8 now picks a new seed after
  loading and builds the tables again [26]. A custom snapshot
    fixes `Math.random` and `Date.now` at the time of capture [27]. **Taken:** no hash and no order of a set in
  a seed.
- **CPython** turned off deep-freezing of code objects: slow to build, outside the normal build, more complex
  start and
  end because the objects are mutable, and a bit slower than loading [28]. **Taken:** the image is a later slice
  with its own measurement.
- **Emacs** wrote its process image to disk (`unexec`). It needed address randomization off and the internal state
  of malloc. The portable dumper walks the heap and writes objects with relocations [29]. **Taken:** typed objects,
  never memory.
- **Wizer** traps each import during initialization by default, and warns that a random value from that time is the
  same in every instance [30]. **Taken:** the same default.
- **Our own:** I ranked natives from a heap that CPython made and called it a result. A seed from CPython never
  enters a product table.

#### 8. Contract sentences (OWNER ONLY)

I changed no contract text. The owner decides whether each sentence needs a change.

| Sentence | Question |
| --- | --- |
| 0215: "Preserve specified observable behavior, including errors, side effects and callback order, while optimizing the implementation." | The analysis seed changes no behavior. The later image runs initializers early. Is that allowed when each effect traps? |
| 0215: "Compiled outputs never depend on a host or fallback Python interpreter." | No change. The evaluator is Molt's |
| 0216: "unrestricted `eval`/`exec` execution paths" | On 12-22 the owner allowed `eval` and `exec` at build time on constant source. The text does not say so. Is a source that the evaluator computed from constants "constant"? `namedtuple` needs yes |
| 0216: "An alias or a literal alone establishes none of those other facts." | No change. The evaluator has the actual callable, globals and locals |
| 0216: "Until these gates are satisfied, dynamic execution and unrestricted reflection remain policy-deferred." | Does build-time evaluation of the sealed Lib pass the gate, or is it outside it? |
| 0216: "runtime monkeypatching as a general semantic compatibility goal" | A patch of a sealed module: this sheet runs it correctly and loses the seed. No new exclusion |

**Other owner decisions carried here:** the reflective roots in the table of "Process state: roots are objects".
The 85 entries that hold
a root (3.3 % of the exported ones) and the eleven primitives that cover 93 of re's 96 natives are in the same
place.

#### The options, and one experiment

| Option | For | Against |
| --- | --- | --- |
| **A. Seed for the analysis, image later** | Smallest claim. No relocation, no hash problem | Startup does not improve yet |
| B. Image at once | Startup too | Every item of section 3 at once |
| C. Evaluate the whole program at its build | Real order of imports, no writes to join | The user's build pays, and user code would run at build time |
| D. Snapshot of Wasm memory | Exists today | One target, and no typed objects for the solver |

I proposed A.

**The experiment, before any product code.** Two parts, both on the farm guest:

1. *The seeds that survive.* Record the read cells of each initializer in the present heaps. Run the sound
solver with
   the rule of section 5 and all roots as objects, first with every native open, then with the wide natives given.
   Print the seeds lost, the modules, and the live holders of the registry and the heap.
   **Prediction:** with every native open, all seeds are lost. With the wide natives given, functools keeps all.
2. *The evaluator.* Run the initializers of functools, re and json in the reference interpreter on Linux arm64.
   Print each refused operation with its count, and compare the heap with CPython's.
   **Prediction:** it stops before the end of `collections`, at `eval`.

**It was to be refuted if** functools loses a seed with its 14 natives given, or if an initializer that met no trap gives a
heap that differs from CPython's in anything but a documented implementation detail.

### The three proposed changes, after the critic (no code)

**None of the three is the next step.** Heap seeds remove the initializer leaks that items 2 and 3 aim at, and
the import handlers that item 1 aims at. Neither the seeds nor the three items narrow the sound arm.
**Bodies for native operations** can, and they come first.

| Item | Needed now | When it comes back |
| --- | --- | --- |
| 1. Raised values by handler type | No. One program keeps 2 wrong bodies through handlers. | A handler of run-time code admits a module in the sound arm |
| 2. One instance per site, store on the call edge | No, not for the library. | Instances that a program makes merge their callbacks |
| 3. Receivers of bound methods | No. The seeded run ends in 2 to 14 ms. | A run with bodies meets many receivers again |

The rest of the program that uses re is mainly tests of containers: 75 wrong bodies and 12 modules alone.
`re.split` alone makes 67 and 13: it tests whether its tuple of extra arguments is empty. None of the three
items covers it.

If one comes back, it has the form below. The earlier text of this page was wrong in the marked places.

#### 1. Raised values are filtered by the type of the handler

Each code body and each `try` body has a value `raised`. An operation without a body raises `*`. A call adds
the values of its callees. A handler is live if an object in the `raised` of its `try` can match its type.
An object goes outward unless a clause surely catches it. A match uses the real MRO of the class, and
neither `__instancecheck__` nor `__subclasscheck__`.

- **Wrong before: "surely caught" with no type yet.** An empty type set proves nothing. The objects wait until
  the set has a member, and the ones a clause withheld stay recorded. A second type releases them.
- **Missing before: lazy imports.** A lazy statement raises `ImportError` where its name is first read. So
  the read of the name raises, in the body that reads.
- **Missing before: `__context__`.** A caught exception goes into `__context__` of each exception that the
  handler raises. It stays reachable there.
- **Missing before: `except*`.** It calls `split`, and so a `derive` that the user wrote. It wraps an exception
  that is not a group in a new group.
- **Missing before: `mro()` of a metaclass.** It can add a class to the MRO of an exception. Such a class
  matches every handler.
- **Absent facts are triggers.** "No `ImportError`" is never stored. Each fact that ends the proof (another
  writer of the registry, a deleted member, an open init) adds a raise. So the solve stays monotone.
- **The cost to reuse:** one module of the library that writes the registry revives the import handlers of
  every program. A sealed solve needs the reason of such a fact, per module, or it loses this item.
- **The gain was stated too wide.** The measured rule counted only `try` bodies made of imports.
- **Prior art:** Doop joined exceptions with points-to sets, filtered by handler [23].

#### 2. One instance per construction site, with stores moved to the call

The object is (class, site). A store `p.k = q` of two parameters runs at the call edge with the arguments of
that edge, as in Cut-Shortcut [22].

- **Wrong before: defaults.** A default enters its parameter when the function is defined, not at a call. Every
  inflow of a parameter feeds the store: an argument, a default, and a call by unseen code.
- **Wrong before: `__new__`.** It can return an instance that exists already. `__init__` then runs on that object.
  So the rule is: for each result `r` of `__new__` that is an instance of the class, run `type(r).__init__`
  on `r`.
- **Sites** include `tuple.__new__`, `Exception.__new__`, `raise C` and `__reduce_ex__`. `copy.copy` needs a body
  or stays open.
- **Cycles.** A store that moves up a recursive cycle stops at a pair that it has seen. The result must not depend
  on which pair came first. So all functions of the cycle keep the store in the body.
- **Bound:** objects at most sites times classes; moved stores at most stores times call edges. The base is
  already 608 MB, so a count comes before any code.

#### 3. The receiver travels on the call edge

- **Wrong before: one bound object per function.** One bound `__init__` would have every receiver in one cell.
  Each store of item 2 would then write each getter to every property. It destroys item 2.
- **Now:** `x.m()` and an implicit slot carry (function, receiver) on the edge and make no object. Only a bound
  method that escapes as a value becomes an object, and only those merge per function.
- **Native methods keep their receiver.** The body of a native operation depends on it.
- **`__self__` has its own column.** It is not a name in the namespace that a bound method shares with its
  function.

**Four programs** hold the counterexamples, with answers from CPython 3.15.2: `discovery_default_feeds_store`,
`discovery_new_returns_cached_instance`, `discovery_lazy_import_error_at_use` and
`discovery_context_carries_exception`. The present solver misses nothing on them. They have not run on Molt.

**Alternatives kept open.** Guarded facts: tag a sealed fact with the modules that justify it, and activate it
per program. Refinement on demand: compute more only for an edge that admits a suspect module.

### Process state: roots are objects

**The one-bit right is withdrawn.** A fresh critic refuted it. `attrgetter("__globals__")(cb)["sys"].modules` reads
the registry, and no native in that line needs the right. The model is now **object capability**: a native reaches
only what it can reach from what it holds. The registry, the frames, the handled exception, the heap, the
subclass lists and the standard streams are ordinary objects with edges. A special native is one that holds a
*root* to one of them.

**The roots do not make the width.** I solved from the sources, with every native open:

| Program | Sound arm | No path to any root | The same, native results constant |
| --- | --- | --- | --- |
| functools | 387 modules, 11,053 bodies | 387 / 11,053 | 387 / 10,927 |
| re | 387 / 11,053 | 387 / 11,053 | 387 / 10,930 |
| json | 387 / 11,053 | 387 / 11,053 | 387 / 10,930 |
| hello | 5 / 54 | 5 / 54 | 5 / 54 |

The middle arm removes the registry, every frame, and each read of `f_globals` or `__globals__` on an open value.
The solver only adds, so a model with roots as objects cannot give less than this arm: 387 or more. No code for the
roots is needed to know it. The model stays, because it is the sound one.

**What makes the width is the arguments.** When natives keep no argument, functools has 226 modules or more with
open results, and 94 or more with constant results. Both runs stopped at their 20 s limit, so these are lower
bounds. An open native calls each function and builds each class that it holds.

**Correction.** The table that stood here gave functools 30 modules after 5 bodies. That run started from the heap of
CPython after its imports. It ranks natives, and it says nothing about a start from the sources.

**How many entries hold a root.** I followed the callers of 26 accessors through the runtime source and read the
direct ones. The limits: names with more than three definitions and function pointers are not followed, and I read
four of the eight exception entries.

| What comes out | Entries |
| --- | ---: |
| The whole of it: globals, locals, frame, traceback | 8 |
| The heap | 4 |
| The handled or pending exception | 8 |
| What an operand names: a module, a global | 8 |
| Import and `runpy` | 32 |
| `pickle`, by a name in the data | 6 |
| One object that the source fixes (`sys.stdout`, `copyreg`, the owner module) | 19 |
| Total | 85 |

That is 2.6 % of 3,320 entries with a body, or 3.3 % of the 2,584 exported. It is under a tenth. It does not
count that every raise stores the frame stack in the exception. Those frames are cells of the exception.

**Which authority carries the fact.** The words exist in `python_effects.toml`: `reads_frame_state`,
`reads_global_namespace`, `reflects_namespace`, `invokes_import_system`. They say *reads*. The solver needs *hands
out*, which is one more effect there. The value per entry goes in `runtime_abi.toml`. Its `effects` column now has 8
rows and other words (`may_raise`, `nothrow_read`), so it must move to the one vocabulary first. `runtime_roots`
stays what it is, an import edge. `op_kinds.toml` gets a projection.

**What the contract says about each root:**

| Root | Contract 0216 | State |
| --- | --- | --- |
| `f_locals` of a class frame in a traceback, body proved free of callbacks and reflection | Excluded, raises `TypeError` | Refused at run time |
| Other `f_locals`, `f_globals`, `f_back`, `sys._getframe` | Not named. "Bodies that can reflect or run callbacks retain their live mapping" | OWNER DECISION, an object meanwhile |
| Handled exception, traceback | Not named | OWNER DECISION, an object meanwhile |
| `gc.get_objects`, `gc.get_referrers` | Not named. The module matrix lists them as a gap to close | OWNER DECISION, an object meanwhile |
| `__subclasses__` | Not named | OWNER DECISION, an object meanwhile |
| `sys.settrace`, `sys.setprofile` | Not named | OWNER DECISION. The runtime stores the hook and never calls it (`noop_stub_inventory.md`, P1) |

"Unrestricted reflection that blocks static reasoning" is the only general sentence. It names no operation, so it
decides none of these rows.

**Seven programs** hold the critic's cases, with answers from CPython 3.15.2: `discovery_globals_through_native_getter`,
`discovery_heap_walk`, `discovery_subclasses_walk`, `discovery_generator_frame_locals`,
`discovery_signal_frame_locals`, `discovery_module_name_object` and `discovery_traceback_frame_locals`. The sound arm
has each body that these programs enter. They have not run on Molt.

**The bodies, by primitive.** For re, 96 open natives each add a module (seeded run). Three are operations on an open value,
so they need no body. By my reading of CPython's semantics, eleven primitives cover the other 93. In greedy
order: scalar arithmetic and boxing completes 16, field load 12, slot call 3, keyed cells 9, allocation 20, identity 21.
Those six cover 81. Lookup by MRO, raise, type of, call and frame access cover the last 12. 34 of the 96 give the
same 248 modules and 4,516 bodies: one open value in the parser of re is enough.

**Bodies alone are not enough.** I gave one side of the natives the best case: they keep nothing and return a
constant. No arm has a root.

| Best case for | functools, re, json | hello |
| --- | --- | --- |
| Every builtin function and every member of a builtin type | 387 modules, 11,044 bodies | 5 / 12 |
| Every runtime entry (`molt_*`) | 387 / 11,053 | 5 / 54 |

Each side carries the full width alone. And with *all* natives silent and constant, functools from its sources has 94
modules or more, above the limit of 60. The same solver gave 30 modules after 5 bodies when it started from the state
after the initializers. So the order is: initializers that run at build time, made sound first; then the bodies, in
the order of a new charge on that sound start.

### What the solve is made of

At `14b638f122` one solve of the library takes 0.84 s, for 761 modules. It has 831,577 nodes and 128,922
different sets. 0.2 % of the nodes lay in cycles, so faster cycle detection [14] gives nothing. Of 542 MB, syntax
trees are 225. As flat columns with shared sets the state was about 34 MB, by arithmetic.

**One lowering made 97 % of the constraint work.** Each key of a dict or set display had its own copy of the
contents of the table: 15.3 million pairs, 8.3 million of them in `html5`. Now all keys share one value. The solve
fell from 3.1 s to 0.84 s and the unions from 49.0 to 3.12 million. Every name in the result is the same.

News already moves alone along edges. 82 % of those unions still change nothing. All of them take 169 ms, so
no change there can save more than about 137 ms.

## (h) Regrets

- **Avoided:** a precise fact joined to a global flag. Each step was correct and moved nothing.
- **Avoided:** one mark for "escaped". One callback kept by a native would have opened its module and
  all that the module names. That is today's global flag again.
- **Made:** I read a small number as a good one. A discovery result that is too small looks the same as
  a precise one. Only the comparison with CPython tells them apart, so it runs first.
- **Made:** I traced one leak at a time and predicted each gain by judgement. Four predictions in a row
  were wrong. One table over all rules gave the order by measurement.
- **Made:** I measured with a search path that held our own `src`. The comparison with CPython looks for missing
  bodies only, so it could not see 90 modules too many. The list of modules now gets a reading by name.
- **Risked:** values merge in shared helpers (`wraps`, `partial`, `copy.copy`, `**kwargs`), because
  calls have no context. Then one hub holds most objects and we get a wide answer again, at a higher
  price. The experiment prints the ten largest value sets and the site that made each one. A hub
  gets context for that callee, chosen by a general rule. It never gets a named exception.

## (i) Tried and refuted: one held set in the demand solver (2026-12-22)

Before this page we tried a smaller repair of the demand solver. `Held` was one set: the classes, instances,
functions and modules that went where the solver cannot follow them. Unknown code could reach only its members.

**It failed its limit.** The probe `required4` had to fall under 100 modules. It stayed at 386, with five named cuts
of the importer. Its table was green: 136 rows that the answer must reach, 0 missed; 30 rows that it need not
reach, 0 wide. So the set was sound there, and it had no middle state: one held module opened the rest.

- **The cause.** The solver records what a value can be, not that a value is unknown. Each reader then assumes
  "unknown".
- **The importer is not enough.** With the two frozen importer modules bound to their native providers and no other
  cut, `required4` has 372 modules.
- **A loss must be typed.** The Rust port kept a hold and lost its release (7446d02408), and wide rules hid that for
  three weeks. A flow function returns origins or a loss, and the loss has one consumer.
- **`Unknown` as an origin is not decided.** In the first solve, between 18.1% and 72.4% of 7,756 receivers would be
  unknown. The rule for `self` moves that share most. These are estimates from the source text.
- **Three false proofs the rows found.** A function stored as `builtins.__import__`, and a module attribute that
  `attrgetter` selects, by a known name and by a computed one. Main had none of the three.

## Sheet: the solver replaces discovery (2026-12-23; for a fresh critic, no code)

**Finding.** The solver can replace the reach analysis of `molt-discovery`. It cannot do so today: the front end
reads facts that the solver does not give. Discovery is also not the largest cost. The compile of the wide set is.

### Measured on ARM (`molt-linux`, main 18d09201d3, full stdlib)

**Discovery against the solver.** The product runs its dev build plan. The solver runs its sound arm from the
sources, with no sealed state.

| Program | Product modules / bodies | Product time, cold / same input again | Solver modules / bodies | Solver solve + load |
| --- | --- | --- | --- | --- |
| hello | 5 / 22 | 0.028 / 0.029 s | 5 / 54 | 0.004 s |
| functools | 388 / 11,395 | 23.5 / 23.2 s | 388 / 11,063 | 0.76 s |
| re | 388 / 11,386 | 25.7 / 25.8 s | 388 / 11,054 | 0.74 s |
| json | 388 / 11,388 | 26.0 / 26.3 s | 388 / 11,056 | 0.78 s |

- The largest product process holds 3,301 to 3,307 MB. The solver holds 345 to 349 MB.
- This is 31 to 35 times faster, not three orders. A user program added to a sealed Lib in memory took 1.3 to
  2.5 ms. That number leaves out the load of the sealed state, which no one has measured.
- The product alone lists 348 generator expressions. The solver analyses them inside their owner. It also lists
  two bodies of `string.templatelib`, which CPython does not enter here. The scan of a template string imported
  that module, and `annotationlib` makes one. HF-1552 removes that edge.
- **The product misses bodies that CPython enters.** `json.dump` to a stream and `Path.rglob` enter
  `_iterencode`, `_iterencode_dict`, `_iterencode_list` and `glob`'s `select_recursive_step`. In a program of eleven
  lines, `yield from second()` loses `second` and the helper `_leaf` that it calls. The solver has the first four. It has not run the last program.
- **No wrong program follows that I can show.** Demand drops only a top-level, undecorated function with a trivial
  body (`flat_callable_declarations`). All other bodies of a listed module are compiled. The eleven-line binary
  prints `[7]`, as CPython does. I did not find why `_leaf` was kept.
- `trunk_landing.py` supports neither side. It extends `sys.path` at run time, and both miss `tools.*`.

**What the width costs.** `wide` is hello with `import functools` behind a test that is false at run time.

| Release build | Narrow hello | Wide hello | Difference |
| --- | ---: | ---: | ---: |
| Stripped bytes | 12,498,168 | 222,732,600 | +210,234,432 |
| Instructions to exit | 41,885,335 | 59,358,622 | +41.7 % |
| First line | 2.96 ms | 7.28 ms | +4.32 ms |
| Build | 5.5 s | 414.2 s | +408.7 s |

- The dev image has 12,488 Lib bodies with 290,258,896 bytes: 23.2 KB for each, median 12.0 KB. Module
  initializers add 71,453,580 bytes. So 11,053 bodies cost about 257 MB in dev.
- Release has no symbols. All 210 MB over those 12,488 bodies is 16.8 KB for each, initializers included.
- CPython runs far less. In dev bytes, the matched rows cost 2.7 to 2.8 MB for functools, 8.3 to 11.5 MB for re and
  9.0 to 12.5 MB for json. These are low: 83 to 120 rows of each program did not match, most of them in the frozen
  bootstrap.
- functools, re and json stop at known errors (`eval` in `namedtuple`, no `_sre`). So their start-up is not
  measured. Wide hello is the clean pair.

**Where a build spends its time (cold discovery each time).**

| Build | Discovery | Lowering | Held compile | Total |
| --- | ---: | ---: | ---: | ---: |
| functools, dev, first | 21.6 s | 7.1 s | 75.6 s | 111.9 s |
| re, dev, same cache | 25.9 s | 8.7 s | 50.3 s | 92.4 s |
| functools, release, first | 26.4 s | 8.7 s | 269.9 s | 310.8 s |
| re, release, same cache | 21.9 s | 8.0 s | 51.6 s | 88.1 s |

The second program needs the same 388 modules and still compiles for 50 s. The amendment below names the cause.

### Rulings this sheet asks for

1. **Width does not block the replacement.** The product is as wide today, so the change adds no byte.
2. **Width is not a small item.** It costs 210 MB and 409 s in release. Precision ranks above discovery speed.
3. **No adapter to the old wire.** The replacement feeds the Rust lowering only, as section (e, files) says.

### What is missing before discovery can go

The front end reads these from the plan. The solver gives none of them yet:

- The writers of each module name, each builtin and each import redirect, with the first writer as a message.
- Own names, deletes, namespace reflection, frame-local writers and rebinding of code.
- Import edges, their closures and the stage order; open imports and provider queries.
- The receiver facts, the declarations, and the runtime roots (3 core, 4 import, 1 native, 1 spawn).

Each is a read over the cells and edges that the solver holds. None may become a second analysis.

### Acceptance: the work that goes

| Work | Today | After |
| --- | ---: | ---: |
| `molt-discovery`: `program`, `transfer`, `scan` and its siblings, `truth`, `result`, `namespace_*` | 32,372 lines | 0 |
| `closed_world/tests.rs` | 2,216 lines | 0, by the ledger rule for tests |
| `owner_scans/program/filesystem/namespace.rs` | 574 lines | 0 |
| The solver (`flow/`), new | 0 on main | 7,320 lines today, without the missing reads |
| Crossings into Python for discovery | 1 request, 3,739 bytes | 0 |
| Response | 47,219,866 bytes | 0 |
| Discovery, functools | 20.8 to 23.5 s | under 50 ms, load included |
| Largest process | 3,301 MB | under 350 MB |

- One field, `escape_writes`, is 41,174,172 of the response bytes (87 %). It repeats (name, first writer) in each
  module, and only diagnostics read it. Python decodes the whole response in 0.115 s, so these bytes are not
  the 21 s.
- Soundness comes first: no module or body that CPython enters may be missing, by name, on every program.

### The sealed state

- **Form.** One file of flat `u32` columns with offsets and no pointers: extents, parents, edges, watchers,
  sets, objects, cells and the frozen hash tables. The program maps it read-only and writes to a private overlay.
- **Size.** The live solver holds 546 MB for 761 modules. Of that, 226 MB is syntax trees, which a delta of a sealed
  module does not need. The arithmetic for the flat form is about 34 MB. It is not measured.
- **Key.** Digests of the Lib sources, the patches, the C providers, the native effect table, the solver and the
  compiler; Python version, target, CPU features, optimization level and runtime features; the search order; the
  lazy-import mode; and each failed lookup. A new file that shadows a sealed module changes a failed lookup.
- **Delta.** Load the program's extents, add its edges, run to the fixed point, then walk from `__main__`. The
  solve only grows, so a shadowed or replaced sealed module cannot be taken back. That program solves from the
  extents: 0.76 s.
- **Life.** The toolchain writes one file per key and owns it. The file goes with its toolchain.

### Options

I read abstracts and search results for these sources, not the full papers.

| Option | For | Against | The one experiment |
| --- | --- | --- | --- |
| **A. Worklist over flat arrays**, with cycle merging [14] | It exists, it is sound on our programs, and a delta takes 1.3 to 2.5 ms | It can only grow | Write the file, map it, solve hello. Pass: under 10 ms and 60 MB |
| **B. Sparse boolean matrices**: CFL reachability as matrix closure [31, 32] | Unions become word operations on many cores. The 2024 work reports large gains over other solvers | Our calls make new edges during the solve. A dense matrix of 705,211 values by 86,948 objects is 7.7 GB. The merged sets of that solve use 31 MB | Dump the final copy edges and compute the closure alone. Pass: under 1/5 of the time A spends on copies |
| **C. Differential dataflow**: Laddder [33] | It takes facts back, so it answers shadowing with no new solve. It reports most updates within 10 ms | It must keep a history for each fact | Count programs that shadow or patch a sealed module. Pass: over 5 % of the corpus |
| **D. Decision diagrams** [34] | Small when sets are regular | Doop reports explicit sets ten times faster [35]. The sets of the sealed Lib are 60 MB | Encode the final sets. Pass: under 1/4 of the size of the shared chunks |
| **E. A build is a query**: key the machine code of each body by its operations and the facts it used; early cutoff [36] | It attacks the 50 to 374 s. Cranelift has such a cache for each function [37]. It works with either front end | Useless if a program changes the facts of most Lib bodies. It removes no byte from the binary | Compile functools and re. Count the Lib bodies with equal operations and facts, by bytes |

**What I would build first: E, if its experiment passes.** Held compile is 1.9 to 10 times discovery in the table above.
Among the solvers I would build **A** and none of the others now.

**The number that changes my mind: 90 %.** If fewer than 90 % of the Lib bytes are equal between functools and re, A
goes first, because the facts must become stable before their code can be shared. *Prediction, weakly held:* over
95 % of the operations are equal, and the 50 s come from a key over the whole program.

**E does not replace precision.** It makes the wide set cheap to build. The binary still carries 210 MB until fewer
bodies are reached, or until the Lib code stays in one shared image.

### Amendment after the first critic (2026-12-23)

**Finding.** The largest build cost was one pass on one application body, not discovery and not library code. The
library code is already reused in full. With that pass repaired, discovery is the largest row of a second build, and
the replacement in this sheet is the next large item.

**The trace.** ARM, one cache, two programs that import `functools`. The columns are the second program.

| Phase, second build | dev, before | dev, pass repaired | release, before |
| --- | ---: | ---: | ---: |
| Discovery (`module_graph`) | 21.89 s | 23.60 s | 20.96 s |
| Lowering | 7.23 | 7.97 | 6.95 |
| Prepare backend input | 3.93 | 4.00 | 3.47 |
| Held compile | 38.99 | 5.68 | 35.51 |
| of which `partial_escape` | about 34.5 | under 0.1 | 31.30 |
| Link | 1.58 | 2.00 | 1.08 |
| Resolve entry | 0.81 | 0.43 | 0.83 |
| Cache write, runtime set-up, seal, analysis | 0.54 | 0.26 | 1.47 |
| **Sum** | **74.97** | **43.95** | **70.27** |

| Work, second build | Count |
| --- | ---: |
| Library bodies compiled | 0 of 12,875, dev and release |
| Library object batches | 1,134 hits, 0 misses |
| Application objects | 1 hit, 3 misses: the program, its entries, its bootstrap |
| Library bytes restored | 569,160,424 dev; 345,671,760 release |
| Bytes written by write calls, dev, no probe files | 3.35 GB: backend 1.49, Python 1.86 |
| Processes that did work | 2: one Python, one backend. The linker ran under 0.1 s of processor time |

- `partial_escape` made 3,429 rewrites of `molt_isolate_bootstrap`, and each walked the whole body. That function
  builds every tuple constant of every listed module. `lane/partial-escape-line` repairs the pass.
- **Crossings into Python are not counted yet.** Discovery is one request. Lowering and prepare are unmeasured.

**Is a library body's code valid for every program?** I compiled six programs against one cache in dev: two
`functools` users, json, subclasses of `enum.Enum` and `collections.abc.Mapping`, a program that rebinds
`os.fspath`, `functools.WRAPPER_ASSIGNMENTS` and `types.FunctionType`, and `tools/trunk_landing.py`. re and a subclass of `OrderedDict` ran before.

- **World premises broken: 0 of 12,875 bodies in every program**, the adversarial ones included. The fan-out through
  inlining is therefore 0.
- **This is not a proof of good code.** All 101 library bodies of hello differ from the same bodies in the wide
  build. `frame_locals_exposed` differs in 97 of them. The wide library already holds the weak facts, so a program
  has little left to break. The price is the speed of library code, and no one has measured it.
- **Parameter facts at an entry: about 10 of 12,875 bodies** declare a type other than the plain word. A generic public
  entry is what we have today.
- **Premises that link time cannot decide.** I found none in these programs. A plugin or a name that arrives at run
  time stays outside the verified subset. A name computed from data that the solver cannot bound is a refusal, not a guard.

**Where hello's bytes are.** Release, 12.5 MB. In `.text`, 7.95 MB:

| Owner | Bytes |
| --- | ---: |
| `molt_runtime` | 4,488,724 |
| `molt_cpython_abi` | 532,348 |
| `molt_*` exports | 516,376 |
| Python bodies, 199 symbols | 420,624 |
| `rustpython_parser` | 384,104 |
| `core`, `std`, `alloc` | 583,688 |
| `num_bigint`, `simdutf` | 268,864 |
| Other | about 757,000 |

The largest parts of `molt_runtime` are `builtins::exceptions` 261 KB, `builtins::types` 232 KB, `builtins::io` 178 KB
and `object::ops_arith` 153 KB. `.rodata` is 2,803,651 bytes, and symbols name only about 300,000 bytes of all data. Its owner
is open. Outside `.text` and `.rodata`: `.eh_frame` 634,028, `.rela.dyn` 441,240, `.data.rel.ro` 413,280.

#### One consumer, one source, one deletion

There is no second path. The solver replaces the producer of a row when the Rust lowering is the only reader of that
row. Until then discovery stays whole, because the Python front end takes no new line.

| Consumer today | Fact | New source | Deleted with it |
| --- | --- | --- | --- |
| `module_graph.py`, `module_graph_cache.py` | modules, reasons, dependencies | the walk from the root over import edges | the plan request and its cache |
| `closed_world_bindings.py` | own names, deletes, foreign writers | stores to a module cell | `namespace_*` |
| `backend_ir.py`, `_select_demanded_bodies` | demanded callables | entered bodies of the walk | the selection; today it can act only on the entry module |
| `frontend_pipeline.py` | premise of each module | the four kinds below | `ModuleNamespaceFacts` and the premise wire |
| `source_body_publication.py` | import closure and order | components of the import edges | `closures`, `closure_of` |
| `static_module_cells.py` | first writer, for a message | a query on demand | `escape_writes`, 41,174,172 bytes |
| `syntax_facts.py` | the response decoder | nothing: the reader is in the same process | 47,219,866 bytes per request |

#### The four kinds are not all reads

The critic is right: four things must be emitted, and the solver emits none of them today.

1. **Writers of a name.** Each store row must keep its site. The first writer is the least (module name, line, column)
   among the rows, so it does not depend on the order of the solve. It is computed only when a message needs it.
2. **Premises.** A cell needs one more bit: *may be absent*, set by a delete, a store on some paths only, or a clear.
   A write through `frame.f_locals` must become a store to the cells of that frame. An unknown frame marks every frame.
3. **Import order.** The import edges need their kind (at initialization, lazy, inside a body). The stages are the
   strongly connected components of the first kind, in dependency order, with the module name as tie-break.
4. **Receivers.** An entry edge must keep (call site, callee, receiver set). One object per class loses the site, so a
   site must be a key of the edge, not of the object.

Each is a column of the solver's own tables. If one needs a second pass over the syntax, this sheet is wrong.

#### The key, and revocation

- **The key holds by construction today.** An object's key is the SHA-256 of the whole closed job that its code
  generator reads: the operations, inlined bodies, extern rows, linkage and slots, with the target, the flags and the
  backend. A fact that changes code must be in the job. So a forgotten fact cannot give a wrong hit, unless the
  generator reads something outside the job. *The rule: the generator receives the job and nothing else.*
- **Revocation follows from it.** A program that breaks a premise changes the job of the body that used it, and that
  body alone compiles again. No guard is needed: the build sees every store.
- **The weak place is the inverse.** A fact with a wide reach, such as `frame_locals_exposed`, changes many
  jobs at once. Scala.js optimizes again only the parts that a change affects, and reports 10 to 100 times
  less time than a batch run [38]. A record of the facts each body used would name the cause of a miss. We need it
  for that, not for soundness.
- **A sealed solve is sound for additions only.** A program that shadows a library module solves from the extents, 0.76 s.
- **The test compares facts.** Modules, bodies, the four kinds and the closed jobs must equal those of a full solve,
  on ordinary programs and on programs that subclass, patch and shadow.

#### End-to-end target

| Counter, second dev build of a `functools` user | Today, pass repaired | Target of this sheet |
| --- | ---: | ---: |
| Wall inside the build | 43.95 s | under 21 s |
| Discovery | 23.60 s | under 0.05 s |
| Library bodies compiled | 0 | 0 |
| Response bytes | 47,219,866 | 0 |
| Largest discovery process | 3,301 MB | under 350 MB |

The rest, about 20 s, is lowering 7.97, held compile 5.68, prepare 4.00 and link 2.00. Most of it plans, copies and
digests 12,875 bodies that did not change. That is the next sheet. 1,000 times on a first dev build is about
0.11 s, and only a library that ships already compiled can come near it.

#### Corrections to the text above

- "Compiles for 50 s; not traced" and option E's prediction are wrong. No key covered the whole program. **Option E
  exists.** What remains of it is to ship the objects, so that a *first* build compiles none.
- "Adds no byte" is not shown. For hello the solver lists 54 bodies and discovery 22.
- `_leaf` was kept because every imported module is a dispatch root (`module_graph.py:920`), and the selection skips
  dispatch roots. The four missed functions stay as differentials.
- **Native Image Layers is the shipped library, with its price** [39]: the base layer gets no closed-world optimization, a base is fixed
  at build time, the images together are expected to be 2.5 to 5 times larger, and peak speed may fall by up to about 20 %.
- Cheaper analysis is not the main build lever there either: RTA cut analysis time by 64 % and the build by 35 %, for
  a 15 % larger image [2]. TPDE reports 8 to 24 times less compile time than LLVM `-O0` [40]; it can matter for the
  bodies of the user's program, which take about 10 ms here.

**Not in this sheet:** wasm, the latency of an edit, a parallel solve, and the move of the Python discovery tests. Each
needs an owner before the code starts.

**Refuted if:** one of the four kinds needs a second analysis; a program changes the job of over 5 % of the library
bodies; or a module or body that CPython enters is missing.

### Regrets to avoid

- We designed a cache for a cost that we had not traced. The cache existed, and its hidden log said so. The backend
  writes its reuse lines to a file that a successful build deletes (`syntax_facts.py:154`).
- We compared solvers for three days and did not measure what a wide set costs. One pair of builds showed it.
- "Three orders faster" compared a delta in memory with a full product run. Compare like with like.
- A fact that no consumer reads can be wrong for a long time. The demand set is one. The new solver's set must
  decide what is compiled, or no test can find its faults.

## Work order and import diagnostics (HF-1445)

On 2026-12-26 the branch solver at `fdf31676d7` failed two independent
checks on arm64 macOS. The installed compiler does not run that solver.

1. In `flow::solve::image::tests::a_relative_name_beside_an_open_name_keeps_its_import`,
   both orders kept `xml.dom` at the default share and both lost it at
   `Some(0)`. The fixture names the package and the relative child separately.
   A completed solve can still omit a required module.
2. With `VALUE_FLOW_SHARE=0`, the image settings and the same inputs, both
   orders finished all eight programs below. The exact module names, live
   (module, body ordinal) pairs and unresolved sites agreed. The **causes**
   at those sites differed in every pair.

| Program | Cause records only in Oldest | Only in Newest |
| --- | ---: | ---: |
| `functools` | 45 | 301 |
| `json` | 297 | 934 |
| `re` | 297 | 732 |
| `dbm` | 0 | 237 |
| `idlelib.__main__` | 268 | 5,119 |
| `builtin_sentinel.py` | 235 | 350 |
| `stdlib_allowlist_calls.py` | 275 | 2,197 |
| `unittest_mock_protocol.py` | 315 | 4,396 |

The observer used the `value_flow` example's image settings, pinned 3.15.2
members (4,133 rows) and roots in order (Molt stdlib, then CPython Lib).
After `finish` and `seal` it compared the full lists with multiplicity.
A source record names the module, operation and cause. The environment
has no operation. Counts include live initializers. Repeating `functools`
reproduced each order's own lists. These are unresolved imports, not
counts of rejected programs.

All 15,998 differences were at operations already marked `Open`. Of those,
15,993 were `Native`. The five `Target` differences mapped to three
3.15.2 calls at `inspect.py:3484`, `sysconfig/__init__.py:361` and
`traceback.py:1921`. The solver fingerprint drops more specific causes
at open sites. Applying that rule to the image made all eight comparisons
agree but broke four of the 16 passing image tests. It hid computed names,
relative anchors and escaped importers. Reject that rule for publication.
Preserve the source operation and its import obligations independently of
the order in which the callee acquires possible values.

**Cost before native effects.** The unmodified `closed-least functools`
run in Oldest order reached 8.43 GiB at 10.94 s and the 8 GiB guard stopped
it. This run establishes no lower bound on module count. In a separate experiment, letting
open values absorb members in the closed arm after the first stage gave
370 modules but 9,994 versus 10,015 live bodies. Across both closed arms
and eight programs, all 16 pairs differed on bodies and four differed on
modules. Discard that change. Keep the 60 s and 8 GiB bounds. An incomplete
run cannot authorize an image or rank native effects.

On 2026-12-27, replaying the solver from `fdf31676d7` on `12dca22ba9`
reproduced the lost relative import. The first cut discarded pending
known names. Sending later names only to the held set also lost the
original relative-import edge. A diagnostic experiment kept that edge
for every contribution, linked held values immediately and ran one
uncut solve. It folded nested entries back to the original key. The
relative witness passed, but the expected cut in the known-name test
was absent. With the pinned 3.15.2 sources and 4,133 native member rows
the 8 GiB process guard stopped the debug `functools` image at 8.30 GiB
after 27.54 s. Discard the unbounded experiment. Keep both work orders,
the bound and exact live-body equality as admission conditions.

The older `340041a431` consumer also needs a publication fence. A source
read error must reach the publisher before any judged row or executable
is released. Runtime admission must precede publication. Neither branch
provides a qualified executable.

### Sealed image consumer and differential controls (2026-12-27)

The backend `--image` request solves against the held provider revision.
It lowers the admitted syntax and binds code slots from the sealed image
without asking the Python CLI to resolve the program or constructing a
second filesystem graph. A request publishes one new file. Row output
is a diagnostic alternative to object emission. There is no intermediate
row file on the object path. The compiler and runtime use one generated
intrinsic manifest identity. An unresolved computed import needs a
source-located refusal, even if the worklist is empty. Dotted module entry
and provisional external providers still need initialization and
admission semantics before this path can accept them.

Use the same source under both work orders and compare the observable
answer including body identities and import witnesses. This is a
metamorphic check. It cannot detect a shared omission. Pair it with an
independent CPython execution. The analogous [apython representation
stress check](https://github.com/jgarzik/apython/blob/main/doc/valuebox.md#testing)
varies storage while keeping the ordinary program as the oracle.

* On the pinned 3.15.2 library, the diagnostic replay agreed across the
  two orders on 33 inputs. Of 66 observations, 54 covered the reference
  imports and 12 lacked providers. The filesystem probe has no authority
  to invent missing native providers.
* A native object linked with the runtime executed the entry and its
  local helper in CPython order, printing `initializing` and then `42`.
  The request admitted seven modules, 113 functions and 16,575 operations.
  A second build also imported `__main__` and printed its name before
  the helper. The solver keys the executing module by that name and
  retains the search name for provider validation. Reimport by the
  search name would require a second initialization and is refused.
  The isolated self-import control admits `__import__(__name__)`. With
  the full SDK the solver still reports an open target at that call.
  A source location cannot stand in for an accepted program.
  The object test does not qualify the installed CLI, LLVM or Wasm.
* The `functools` diagnostic still reached 418 modules and 12,676 live
  bodies. Solve took 2.01 s with about 940 MiB peak in the measured
  allocator. This misses the size, latency and memory budgets. Native
  member identity does not prove a native's effects. Keep HF-1445 open
  for the producer and for the independent coverage check.

### Demand at the image boundary

The same filesystem search admits either an executable source or a graph
input. Both check every applicable digest before reuse, including negative
and refused providers where a source was captured. A disagreement between
the SDK and a native support pin is an error. Only graph inputs publish
declarations, namespace summaries, callbacks and graph revisions at
admission. A later lowering rule can still request its own branch facts.

The solver builds constraints directly against one name table. An ID
belongs to one solve. Compare spellings across solves. Both image
projections check completion, provider identity, bottom values and import
obligations. Only the full projection expands value sets into read
answers and indexes writers and bodies. The dynamic namespace consumer
cannot call those APIs. A future specializer must request those facts.

The internal `--image` request reports `open_import_sites` and
`native_import_sites` by default. Its `unlistable` array always holds
each import whose target, anchor or export has no known name, with root
and site provenance. Set `trace_imports` to `true` to add the open and
native sites. A site can have multiple causes. Neither mode makes an
open call pure.

Set `progress` to `true`, here or in a `--build` request, to get one JSON
line on stderr when each stage ends, and one when the solve starts again.
A build that never ends gives no reply, so the last line names the stage
before the one that still runs.

A listed import refuses nothing (owner, 2026-12-18). Section 3.3 of the
[import contract](../spec/areas/compat/contracts/import_system_contract.md)
gives the rule: the unknown part adds no module, and the run time
resolves the name among the modules of the image. A miss raises
`ModuleNotFoundError`. The measurements below that count these imports
as refusals predate this rule in the image.

On 2026-12-27, randomized paired local runs on Apple Silicon compared
`011f7552b7` and this change in `dev-fast` with the pinned 3.15.2 library.
Each process received the same file request with independent cache roots
and a fresh destination. The timer covers the backend process through
output collection. It excludes Cargo, linking and guest execution.

| File | Pairs after warm-up | Median wall before and after | Median reply bytes before and after |
| --- | ---: | ---: | ---: |
| Import the running module and a local helper | 8 | 458 and 449 ms | 120,580 and 894 |
| `__import__(__name__)` | 5 | 27.3 and 19.7 ms | 119,818 and 911 |
| `import functools` | 3 | 4.48 and 3.10 s | 55,843,698 and 121,292 |

The helper produced one object digest across 19 builds, including the
trace control. The linked executions printed the running module name,
the helper's initialization and 42. The small wall difference is
inconclusive. The second and third rows measure time to refusal.
For `functools`, both arms saw 419 modules and 649 refusals. All 388,849
observations matched with tracing enabled. The highest recorded stage
peak fell from a median 922,816 to 772,080 KiB. Binding still took
3.03 s of 3.10 s. No change to image precision, flagship qualification
or guest speed follows from these measurements.

### Import cause storage and order

The [effect solver](../../runtime/molt-discovery/src/flow/solve/effects.rs)
keeps a byte of causes per source operation in a lazily grown column for
each module. The first bit schedules one operand hold. Further causes
update the mask even after that hold runs. The environment has a mask
and no operands. Only computations can have readers. Each keeps a link
to its readers and a delta for propagation. A new reader immediately
receives any known causes, including across a cycle.

[Sealing](../../runtime/molt-discovery/src/flow/solve/image.rs) visits
the environment first, then modules in name order, operations in source
index order and set bits in cause order. Count all causes before filtering
to the requested witnesses. This removes the final trace sort. For
the same solved facts, the two work orders emit the same ordered
witnesses.

On 2026-12-28 the release Cranelift backend on arm64 macOS ran against
`bc500e1a7889` with CPython 3.15.2 inputs and SQLGlot 30.24.0. One warmup
pair preceded eight pairs per request, alternating which binary went first.
Each arm used an empty cache followed by an immediate repeat. The table
uses median cold peak RSS at the reported stages and the median of paired
wall-time changes through collection of the reply.

| Request | Peak MiB before / after | Cold wall | Repeat wall |
| --- | ---: | ---: | ---: |
| ChainMap | 619.66 / 612.04 | −0.77% | +0.25% |
| SQLGlot | 909.20 / 900.82 | −0.91% | −0.40% |
| ChainMap with full trace | 639.31 / 635.92 | +0.60% | +2.95% |

The source slot shrank from eight bytes to one. Whole-process savings
were smaller. All 387,603 ordered trace rows matched. Both compilers
reported 648 refusals on each of ChainMap, functools and copyreg, and
675 on SQLGlot.
These are times to refusal. Binding still dominates the run.

In the first trace sample the two cold wall medians were 1,374 and
1,511 ms. Large swings between adjacent pairs made that difference
sensitive to sampling. A separate 12-pair cold trace run split evenly
on wall time, with a median paired change of −0.11%. Sealing was faster
in every pair, from a median 24.59 to 17.60 ms. The measurements support
a smaller working set and faster full-trace sealing. Overall compile
speed remains unproven.

### Keyed operations on an open receiver (HF-1445)

An unknown receiver can supply an unknown result. A concrete table
that reaches the same operation still contributes its key protocols.
Use the ordinary rules for item reads, stores and deletes on containers
and namespaces in either arrival order. Keep the original store watcher
so a later named expansion can recover the field. A slice can select a
sequence result from a list, tuple or an abstract native result that
could be a sequence. A dictionary can use a slice as a key. The lookup
returns an entry without making the dictionary itself a possible slice.

On 2026-12-29 the dev-fast discovery example on macOS arm64 compared
both work orders on 84 small programs and provider configurations.
CPython 3.15.2 ran each program. With a declared print or len builtin,
18 comparisons lost a native operation in one order before the change.
All 84 agreed afterward. The [solver tests](../../runtime/molt-discovery/src/flow/solve/image.rs)
also require the expected key protocol and exclude an unrelated one.

The first repair of keyed operations still left one difference.
With 49 builtin callables, the SDK and the pinned library roots,
only Newest reported `molt_function_set_builtin` for functools.
That difference led to the following investigation.

### Metaclass method binding (HF-1445)

On 2026-12-30 a class with a method on its metaclass lost the import
requested by that method when an unknown receiver reached the read first.
A class attribute can come from the class hierarchy or from its metaclass.
Both searches and their hook effects now run for the known class in
either order. A later metaclass or definition reaches the original read.
The solver keys a bound class method by the function and the singleton
class receiver. Reading `B.load` no longer adds B to a saved `A.load`
when the classes share a metaclass. The regression checks the receiver
of each alias because both have the same public body identifier.

A first implementation also expanded every known type reaching an open
instance. That duplicated the work of the instance projection and drove
the oldest-first SQLGlot peak from 801 to 1,543 MB. The solver now uses
metaclass binding for class receivers and keeps the existing projection
for open instances. The same peak was 818 MB and reverse order used
871 MB against 872 MB before. Peaks for functools and JSON rose from
526–561 MB to 614–645 MB. No timing improvement is established.

With CPython 3.15.2 as the oracle, the two orders matched 2 and 7 of
17 child module sets before and 10 each after. All five disagreements
between orders disappeared. Five decorator cases and one formatted
hook argument still missed a provider. A shadowed decorator admitted
an extra one. In separate SQLGlot, functools and JSON discovery runs
both orders kept all loaded names and unresolved sites. They recorded
251, 125 and 125 additional absent names respectively. Attribute
spelling alone cannot establish a decorator's identity. The SQLGlot
loader still needs its retained callable and computed argument.

### Shared discovery work (HF-1445)

A value has a full set of objects and a pending subset. A reader that
arrives late receives the difference immediately and the queued additions
later. Before the first delivery the entire set is pending. A reader
that needs only the open marker can test the first word of each set.
The receiver determines the selection rule. A separate spelling source
can supply the actual history.

#### Runtime dependencies and class lookup

The selected provider supplies the runtime imports of that exact
source revision. Queue them only on first installation. The solver
processes them as runtime requests after publishing the provider
answer. This lets a cycle reuse the original module and keeps an
ordinary missing dependency observable. The source import site
that triggered installation does not own these requests.

Only a definite local class binding can defer a search through base
classes. Keep its name in subscription storage until deletion, escape
or a change of class order makes that search necessary. Consume the
definite fact before subscribing. A nested lookup sees the remaining
names in order. The lookup owns its destination throughout.

On the reader candidate based on `256f66715ead`, before the provider
change, six bounded runs covered JSON, SQLGlot and functools in both
orders. The former history held 121,416 to 570,963 lookups per run.
None needed a deferred queue in these runs. Peak requested heap fell
by 3.8 to 16.0 MB. All 72 sampled work and graph counts matched.
CPU time moved in both directions. Each large input remained unfinished.
A private class can still defer names. One extra subscription at a
block boundary can reserve 8 KiB, retained through the solve.

#### Storage and delivery

The solver stores ordered sparse words in separate index and bit columns.
Large rows share immutable intervals. A change detaches the affected
storage. A shared interval can prove that a destination already has an
offered change. Equal contents alone cannot establish that two values
will continue to grow together. A cycle needs a return path as well.
When values merge, retain both delivery histories and replay only what
each side missed.

A registration has an immutable receiver and rule, with its own origin,
progress and subscribers. For an open receiver, intersect the incoming
word with the relevant object-kind column before enumerating members.
Keep the original object order and cancellation boundaries. Binding
partitions identities that copy directly from those that require method
or descriptor dispatch. Readers share that partition for one delivery.
Each still owns its receiver, destination and effects. A nested delivery
has its own snapshot.

Evaluate arguments and expansion protocols even when binding will fail.
An impossible keyword cannot become valid after a default changes.
Retry only a binding whose omission a later default could repair. Keep
keyword forwarding live for later field writes.

#### Diagnosing a large image

Read `Solver::first_exposure` before consuming the solver. It records
the first transfer that exposed the process heap, its charged work and
the original destination. A missing location means no source line could
be established. An open operation has no callable identity. Its label
must never select a native implementation. The observation is specific
to the work order and cannot justify a narrower transfer.

The filesystem example reports this observation on stderr, including
whether the solve finished. For a CPython library run, pass
`--upstream-lib PATH` after the mode and before the entry names.
The directory must already appear in the search roots. The example
and backend install the same generated frozen aliases. A missing
bootstrap source, conflicting alias or application package shadow
cannot supply the required file. The backend owns release and file
pin validation.

#### Evidence and limits

A bounded comparison of the shared interval representation against
covered copies at matched JSON work counts reduced peak RSS by
30.7–53.6% and child CPU by 4.2–15.7%. These are discovery measurements
from an earlier stage. Later changes to scheduling, provider search
and reader storage require a fresh comparison before attributing a
product speedup.

On the module-image integration branch, both JSON work orders first exposed
the heap through an open comparison in `re._compiler` at line 18 after
10,354 charged units. An absent provider had opened the receiver of
a `MAGIC` read. A missing member in a partial native inventory cannot
prove absence. Both runs with the selected library were unfinished at
12 seconds. Without the library selection, Oldest refused a missing
frozen bootstrap root. Newest reached the limit before reproducing
that failure. These observations do not qualify the separate main
checkout. Compare complete images, imports and live bodies in both
orders on JSON and SQLGlot before claiming convergence. Measure cold
and edited builds through the product entry point.

#### Bound attribute experiments

A bound method reads its function's attribute cells. A native method
or descriptor can still observe the individual receiver. Once unseen
code holds the process, the experiment shares a traversal only for
attribute reads without a native entry on the method type. Each reader
runs its own transfers and records its own effects. A nested reader
that changes the completed read forces a return to scalar delivery
at the next original member.

A first trial copied retained positions. Its final pair used less CPU
on JSON but more on SQLGlot. A second trial recorded only consecutive
repeats during the second reader's ordinary pass. A single eligible
reader needs no directory. The lookup retains the exact function ID,
so a collision costs reuse. No range crosses a cancellation window.

At a limit of 2²⁷ charged units, the second trial on `bb7768ce0539`
used 43.239 CPU seconds against 43.141 for the cursor over twelve paired
comparisons. Both orders covered JSON, SQLGlot and functools. The
pairs agreed at 144 checkpoints on steps, joined words, deliveries,
module and value counts and the number of registered readers. The
follow-up on `1a32f1f8950a` widened the learning counter to usize and
observed 7,301,163 skipped visits out of 13,208,718 replay inputs across six
bounded runs. All these images were unfinished. Keep the cursor and
leave both projections out of the proposed switch. The CPU measurements
show no consistent improvement. Establish which process effects expand
the graph before adding more reader state.

#### First entry after process exposure

The Rust value_flow example on `1a32f1f8950a` recorded each region's
first activation and the active requesting region at module installation.
These samples use the proposed cursor, a fixed provider inventory and
the first sampled step at or beyond 2²² charges. The example has its
own filesystem loader. Its results do not qualify the backend image.

| Input | Queue | Modules | Installed after exposure | First path through a held function | Regions |
| --- | --- | ---: | ---: | ---: | ---: |
| pass | Newest | 4 | 0 | 0 | 216 |
| pass | Oldest | 4 | 0 | 0 | 216 |
| math | Newest | 6 | 1 | 0 | 248 |
| math | Oldest | 6 | 1 | 0 | 248 |
| json | Newest | 418 | 383 | 359 | 73,539 |
| json | Oldest | 416 | 381 | 357 | 77,659 |
| functools | Newest | 413 | 391 | 371 | 63,094 |
| functools | Oldest | 416 | 394 | 374 | 77,413 |
| sqlglot | Newest | 500 | 480 | 416 | 94,818 |
| sqlglot | Oldest | 495 | 475 | 411 | 99,260 |

Only pass and math sealed. The other six runs refused unfinished.
In those six, no region first became live through the ordinary function
call transfer. Calls can still use a body already activated by the
held-value sink. The path column follows the active requester through
first entries until it reaches the sink or runs out of recorded parents.
It counts each module once. Another path could still require that module.

Process exposure alone does not predict graph size. Both controls also
entered held functions. Before narrowing a process effect, establish
which values can actually escape and retain every possible subsequent
call, registry observation and import. Any missing proof keeps the
conservative transfer. Compare completed results in both orders.

#### Later requests for held functions

A successful source binding asks to enter its function body even if
the body is already live. The first successful binding therefore
identifies a distinct body and subsequent cached supplies cannot add
a new one. In all six unfinished runs every such body was already
live through the held-value sink. In the newest-first pass control
one of ten bodies first entered through an ordinary call.

The first three numeric columns track the same module installations
recorded at 2²² charges. The first counts paths through a held
function. The next two count those paths on which a held function
also received a successful source binding by each checkpoint.
The last two count distinct function bodies at the later checkpoint.

| Input and queue | Paths | Bound by 2²² | Bound by 2²⁷ | Held bodies | Also bound |
| --- | ---: | ---: | ---: | ---: | ---: |
| Newest-json | 359 | 191 | 206 | 12,940 | 3,837 |
| Newest-sqlglot | 416 | 198 | 215 | 15,534 | 4,316 |
| Newest-functools | 371 | 193 | 212 | 12,362 | 3,756 |
| Oldest-json | 357 | 208 | 208 | 12,377 | 3,833 |
| Oldest-sqlglot | 411 | 180 | 209 | 15,623 | 4,420 |
| Oldest-functools | 374 | 215 | 219 | 12,377 | 3,833 |

All six traces matched the earlier first-entry and installation
events through the first checkpoint. They matched the cursor's
graph and work counters at 72 samples. The controls sealed and the
large inputs still refused unfinished. A later binding can itself
depend on the held function, so this overlap establishes neither
independent reachability nor which bodies could be removed.
An escape proof must account for alternatives as well as first entries.

#### Memory at comparable reader counts

In the release-fast filesystem example, stop at the first solver loop
after 1,048,576 indexed registrations. Each row compares one run of
`bb7768ce0539` with one run of the candidate on the same provider files.
Both used 749 native members without selecting an upstream library.
The candidate excludes temporary read snapshots from the index count.
The allocator tracks all requested bytes including those snapshots.

| Order | Import | Modules in each | Main peak MB | Candidate peak MB |
| --- | --- | ---: | ---: | ---: |
| Oldest | json | 422 | 665.7 | 468.6 |
| Oldest | sqlglot | 506 | 771.7 | 592.4 |
| Oldest | functools | 422 | 735.5 | 478.4 |
| Newest | json | 422 | 681.9 | 475.0 |
| Newest | sqlglot | 504 | 758.9 | 561.3 |
| Newest | functools | 418 | 678.3 | 454.7 |

Peak requested heap fell 23.2–35.0% at that threshold. The graphs still
differ. For example, Newest JSON held 835,228 values on main and
863,381 in the candidate. The work counter also changes when a
projection discards objects before dispatch. It cannot match progress
across these versions.

In separate 6.5 second runs, Newest JSON peak process RSS increased
from 1,013 to 1,189 MB. RSS fell in the other five pairs. All six pairs
refused unfinished images. The empty program, math import and sqrt call
sealed in both orders with matching reported discovery facts.
The measurements leave both convergence and product latency open.

### Native calls through open values (HF-1445)

An unknown value rules out specialization. It cannot stand in for
the effects of each concrete call. The old join kept all targets that
arrived first, then filtered later arrivals by object kind and native
identity. Reversing the work order could erase a call. For example,
`x = {1}` followed by `x.add(2)` lost `set.add` in Oldest with just
that method declared. A late float could also lose its descriptor in
both orders. Equality between two answers alone missed this defect.

Every join now takes the same union of sparse words. The first unknown
alternative still exposes earlier objects to the escape sink. Each
constraint decides which alternatives matter. Attribute lookup and
mutation keep concrete methods and stored callables even beside an
unknown receiver. A zero-argument `super()` can preserve its lexical
class when the receiver is unknown. Its bases contribute possible
methods. The open alternative stays live because a subclass can alter
the search order. Saving a method can activate its runtime roots.
Only a call executes its method body.

On 2026-12-29 the dev-fast example compared both orders on macOS arm64.
CPython 3.15.2 call traces confirmed that one order omitted a builtin
that actually ran in 36 of 135 cases and a bound method in 40 of 126.
Both groups now agree in every case. All 30 additional receiver and
descriptor cases agree, up from 20. The original 84 keyed controls
still agree. The [solver tests](../../runtime/molt-discovery/src/flow/solve/image.rs)
also check presence on real calls, absence on saved methods and late
descriptor delivery before and after reader registration.

Both orders now agree on the complete image comparison for functools
(419 modules, 12,677 live bodies, 387,591 causes) and SQLGlot
(503 modules, 16,009 live bodies, 534,390 causes). These observations
use the same 49 callable facts and source roots as the earlier run.

The Oldest run now lists 586 unmodelled native names on each workload,
including `molt_function_set_builtin`, up from 10 and 6 respectively.
The module sets and cause counts stayed fixed. Both workloads report
three additional absent names, `">>> "`, `"built-in"` and `"frozen"`.
The number of stores that may reach every namespace rose from one
to three. These are conservative possibilities. A guest trace is
still needed to measure coverage and distinguish spurious demands.

The more complete solve costs time and space. On the same host, two
pairs per order alternated which binary ran first. The table gives
the median process time and largest peak in the example's counting
allocator across four processes per binary. The two other columns
use a separate Oldest run with solver counters at seal.

| Input | Wall seconds before / after | Peak MiB before / after | Joined words before / after | Distinct invocations before / after |
| --- | ---: | ---: | ---: | ---: |
| functools | 3.458 / 4.473 | 587.86 / 734.14 | 16,854,226 / 19,801,157 | 248,633 / 258,850 |
| SQLGlot | 5.246 / 5.837 | 969.83 / 974.00 | 27,780,134 / 29,177,178 | 342,113 / 354,371 |

The host was shared. The word counts include repeated inputs.
On functools the space reserved for set rows and their pool at seal
grew by 96 MiB in Oldest. On SQLGlot it stayed fixed. Reduce retained
capacity and repeated work while preserving the call evidence. These
comparisons establish neither a frontend switch nor a linked guest result.

### Space for the complete union (HF-1445)

The pool for functools in Oldest grew past 8,388,608 slots by 69,892.
Doubling both columns left 95 MiB of spare capacity. This was separate
from the 2,973,481 free slots available for reuse by row size. Keep the
row classes and their free lists. Grow the index and bit columns together
by half, or to the required end for a larger batch. Apply the same rule
to the full and pending row tables. The smaller actual capacity governs
growth. Both allocations must fit the row address space and the byte
limit of the wider column.

Before the first delivery the full run is the delta. Insert directly
from the ordered input, skipping zero words in both directions. After
delivery, record only new bits in borrowed scratch space. A word can
gain bits without opening a gap. A duplicate leaves any pending delivery
intact. Of 7,429,814 joins on functools in Oldest, 1,649,080 preceded
first delivery and 5,928,625 added nothing. These groups can overlap.

The paired measurement used the complete union on both sides and the
`dev-fast` discovery example. Two pairs per order reversed which
executable ran first. The first two measures show median
process time and highest allocator peak across both orders. The last
two show the capacities of the four columns at seal in separate runs,
excluding scratch and free lists. All sizes are MiB.

| Input | Wall seconds before / after | Peak before / after | Oldest at seal | Newest at seal |
| --- | ---: | ---: | ---: | ---: |
| functools | 3.229 / 3.207 | 734.14 / 660.49 | 215.82 / 151.62 | 119.82 / 106.00 |
| SQLGlot | 5.455 / 5.308 | 974.00 / 907.23 | 228.63 / 161.86 | 228.63 / 161.86 |

The pool grew eight more times above 4,096 slots on every comparison.
Peak allocation fell in all four cases. Timing was mixed on the shared
host. Oldest functools rose from 3.177 to 3.198 seconds and one Newest
SQLGlot control took 7.778 seconds. These samples establish no general
speedup. Joined word counts, row classes and all 586 unmodelled native
names matched the control in each order. Both full images still agree
across orders. Native effect coverage remains open.

### Allocation and delivery (HF-1445)

A transfer has two obligations. Publish a concrete allocation even
if its result is discarded. Also deliver the result to its destination.
Before the first process escape, the allocation inventory and the set
held by unseen code are distinct. Escape drains that inventory once.
Later allocations go directly to the held set. Publication identifies
which sink already accounts for the object. A queued Hold can still
have work to do. Only delivery to its reader sets the processed bit.

At the destination, opening an already open value adds nothing.
A new concrete operand can still require a call, a store or an import.
Resolve the representative first. The sparse union reports whether
this offer added nothing, added members or opened the value. Its
answer is independent of earlier facts awaiting delivery. On first
opening, expose the whole row to an incomplete sink before promoting
a queued copy to escape. On later growth of an open row, expose the
incoming batch. Preserve the independent cycle check on unchanged
edges and schedule a merged row from its reconciled history. New copy
edges still receive the full source immediately. Delaying pending
members there would change what an intervening lookup can see.

On 2026-12-29, paired macOS arm64 measurements used the same
`dev-fast` discovery example and complete union on both sides.
Each pair ran the two binaries in fresh processes. Two pairs per
order reversed which ran first. The table gives median process
seconds across the four runs per binary. Separate counter builds
measured calls to the sparse union.

| Input | Wall seconds before / after | Oldest joins before / after | Newest joins before / after |
| --- | ---: | ---: | ---: |
| functools | 3.345 / 2.919 | 7,429,814 / 3,749,497 | 7,944,134 / 4,265,491 |
| SQLGlot | 5.540 / 4.752 | 12,342,519 / 6,273,452 | 14,417,159 / 8,348,011 |

All eight pairs favored the change on this shared host. Highest
allocator peaks stayed at 660.49 and 907.23 MiB respectively.
Attempts to enqueue fell by 41–49%. Actual queue insertions,
promotions, cycle probes, merges and solver steps matched for
each order. The ordered import diagnostics matched byte for byte,
including 387,591 causes on functools and 534,390 on SQLGlot.
Each image retained the same 586 unmodelled native names. These
measurements cover discovery only.

### Computed module names (HF-1445)

Order agreement can hide a missing module. On 2026-12-29 the SQLGlot
30.24.0 pipeline on CPython 3.15.2 emitted the expected 58,110 bytes.
Import audit events, calls to `_find_and_load` and new module keys
all included `spark` and `spark2` under each of `sqlglot.dialects`,
`sqlglot.generators`, `sqlglot.parsers` and `sqlglot.typing`. The
first demand was for the Spark dialect. Seven ordinary imports
followed. Both Rust work orders still admit 503 modules on the
unchanged driver and omit those eight providers.

To isolate the cause, keep the same search roots and 49 startup
callable facts. A literal call to `importlib.import_module` for
the dialect admits 511 modules including all eight. Assign the leaf
to a variable and build the name with one f-string field. Before
this change both orders admitted 419 and missed all eight. They now
admit the same 511 as the literal control, with one additional
unresolved target. A known alternative does not close an open site.

#### One producer, many readers

The extent recognizes literal fragments around one field without a
format specification. A literal-only join supplies its own constant.
Every field and specification still runs in source order when the
join cannot be evaluated. Scalar conversion and concatenation share
the existing fact rules, byte limits and Python code point handling.
Without target Unicode tables the shared evaluator now leaves non-ASCII
string `!r` unknown. It cannot safely guess which characters need
escapes. A plain string identity preserves the incoming fact.

A source scalar can produce a new exact string once. That string is
terminal. Imports and other readers can still see its spelling.
A second transformation that can change the text widens to an unknown
constant. The same spelling can reach a join as both a literal and
a terminal result. Keep both origins. Reconstructing an attribute
key or module name must not renew the ability to grow text in a
cycle. This finite rule loses some acyclic compositions too.

A field publishes one group when the first exact spelling arrives.
The group points to a private set of terminal strings keyed by the
original field. A copy, call or type lookup moves or observes one
group. An operation that reads the text subscribes its existing
reader to that set. Its original receiver still decides how to
interpret an open value. Resolve that receiver again for each
delivery because a merge can open it after subscription. A second
reader of the same spellings can remain closed. The final image
and bottom checks inspect the full payload. A namespace writer
has one key when every alternative has the same exact spelling.

The formatting protocol retains registered runtime providers.
Opaque descriptors and custom callbacks keep their effects.
Conversion can return a string subclass with its own
`__format__`. Its result flows to the formatting step, and an
unsupported result still leaves the import target unresolved.
Custom format specifications currently supply unknown arguments to
the protocol. Multiple flowing fields have no relational result.

#### Evidence and limits

The discovery example ran on macOS arm64 with `dev-fast`. Sixteen
small programs declared only the builtin importer. The count missing
at least one CPython-requested leaf fell from ten to four in both
orders. Addition, split, strip and the combined split and strip case
still missed. Four controls with the startup inventory, including
`importlib`, improved from two misses to zero. A separate sequence
changed the key, removed its provider, restored the provider and
restored the key. Both orders in fresh processes agreed with CPython
on the requested or absent leaf at each step. This does not measure
retained invalidation or execution of a linked guest.

Publishing each formatted result as a separate object increased
the SQLGlot allocation peak to 1,189 MiB. In a diagnostic comparison
on the newest-first order, producing new strings instead of only
passing through identity formats added 46,575 terminal objects and
17.1 million deliveries to readers. Grouping kept the observable
image summaries of the eager experiment, including absent names
and cause counts. It also kept the original projection for open
operands. Expanding all possible member names on an open receiver
reached 5.12 GiB of process RSS in a separate experiment that we
stopped.

Each input ran in four pairs of fresh processes, twice per work
order with the starting binary reversed. The control is the preceding
allocation and delivery change. The table reports median wall time
and highest allocator peak. All eight pairs were slower with the
additional coverage. This is a correctness improvement with a measured
discovery cost on the shared host.

| Input | Seconds before / after | MiB before / after | Import causes before / after |
| --- | ---: | ---: | ---: |
| functools | 3.059 / 3.342 | 660.49 / 665.40 | 387,591 / 379,017 |
| SQLGlot | 4.864 / 5.121 | 907.23 / 914.03 | 534,390 / 517,156 |

The full comparisons still agree across work orders on modules,
providers, requests, live bodies, causes, reads, writers and native
roots. More exact strings also reach unrelated calls through shared
values. The absent-name counts rose from 1,329 to 2,390 and from
1,393 to 4,487 respectively. Some are message text. Measure request
provenance and the cost of constructing unused spellings before
increasing the precision of more producers.

The next SQLGlot proof must follow the argument through splitting,
unpacking and stripping into the dynamic import. Keep the actual
request trace and require all eight providers on the unchanged
driver. Seven of nine separate stress probes still miss at least one
requested leaf, including repeated fields, mixed inputs, specifications
and recursive formatting. An unresolved site identifies the gap.
It does not establish provider coverage.

### Demand for formatted strings (HF-1445)

On 2026-12-29 we measured which operations actually requested the
spellings of grouped fields. The private sets had the following sizes
at `d38c2420cecd`. Both orders gave the same counts. A group without
a live subscriber can still be inspected by a final read or a fingerprint.

| Input | Groups with a live subscriber | Groups without one | Members without a live subscriber | Bytes of those members |
| --- | ---: | ---: | ---: | ---: |
| functools | 9 | 241 | 41,101 | 2,425,779 |
| SQLGlot | 13 | 592 | 47,631 | 2,713,568 |

Each member counts once per group. The bytes sum the lengths of its
possible outputs, including any shared strings. They measure how much
text a producer would construct, independent of allocator reuse.

#### Admit before publishing, assemble on demand

Conversion effects, unknown alternatives and the limit on the
surrogatepass length are decided at the field. A reader cannot change
admission. Each field has fixed literal ends, so equal middle strings
give equal spellings and distinct middle strings stay distinct.
The private set can therefore hold the exact converted fragments.
One indexed literal table gives the scalar and its first constant
object. Even if the same text can be a source and a terminal, only
one object represents its bytes inside that set. Public values still
keep the two origins separate.

The first live spelling reader turns the private set into terminal
constants. The queue already distinguishes observations delivered
from those pending. Keep the same position and relabel the two sets
separately. Otherwise a late reader could miss a key when its receiver
opens before the next delivery. A subsequent reader uses the same
terminal set. A read-only query can inspect a spelling without
subscribing or changing that history. Final key checks, bottom proofs
and the fingerprint see the same strings in either representation.

The discovery example used fresh `dev-fast` processes on the shared
macOS arm64 host with the same roots and startup inventory. Four pairs
per workload covered both orders and reversed which executable ran
first. Times are medians and memory is the maximum counted allocation
peak. The candidate was faster and used less peak memory in all
eight pairs. SQLGlot controls ranged from 4.689 to 8.010 seconds.
The time differences need confirmation on a quiet host.

| Input | Seconds before / after | MiB before / after | Modules | Absent names |
| --- | ---: | ---: | ---: | ---: |
| functools | 3.608 / 3.512 | 665.40 / 654.48 | 419 | 2,390 |
| SQLGlot | 5.508 / 5.238 | 914.03 / 899.39 | 503 | 4,487 |

In a separate diagnostic build the before and after fixed-point
fingerprints matched, including every module part, in both orders.
There were no unkeyed rows. The live group counts, member counts,
delivery counts and steps matched for each order. The solver had
73,579 objects instead of 110,636 on functools. SQLGlot fell from
137,593 to 94,469 in oldest-first order and 94,470 in newest-first
order. The one-object difference is in terminal constants. Both
orders interned 47,417 literals. These counts describe physical work.
The number of words joined rose by up to 0.14% on functools and fell
by up to 0.78% on SQLGlot. Fingerprints were off in all timing runs.
All 437 ordering controls still agreed.

#### Which caller asked for the name?

Three import receivers in `sysconfig`, `unittest.loader` and `doctest`
subscribed to groups on both workloads. On SQLGlot each saw 2,460
terminal object identities across thirteen groups. Of the 3,094
additional absent names from the previous experiment, 2,205 reached
the source loader and 1,888 also matched a grouped spelling at those
receivers. On functools those counts were 702 and 628 of 1,061.
A single loader call may consult several files or none. A name match
alone cannot identify the caller that caused a lookup.

A separate experiment has two providers, each with a distinct imported
child. Two calls return names and only one result goes to an import.
With distinct callees the selected provider and child match CPython
3.15.2. When the calls share a callee, the image also admits the other
provider and child. This happens with plain names and with formatting
inside, before and after the shared function. Swapping the arguments,
reversing the calls and changing work order preserve the discrepancy.
The grouped and deferred solvers each fail exact set equality on 32
of the 40 observations. Extra modules in an image do not establish
that the guest executes them.

A second comparison varies the head and trailing setting independently,
with two choices each and two work orders per case. A single function
receiving both arguments and returning the first is precise. Importing
both results of a shared helper is also precise. Returning through a
second helper, capturing a parameter in a closure and using a shared
function that imports during evaluation each admit the unrelated
provider and child. In the last case both calls' own imports are
required, even when only one return is used.

Ordinary and starred unpacking also admit the setting as a provider
when the input sequence is already explicit. Splitting, stripping and
the combined selector instead miss the requested provider and child
and leave an unresolved target. Across these 80 observations, 16
matched the exact provider set, 40 admitted extras and 24 missed
providers. This is a comparison of fresh discovery images against
CPython imports, independent of the timing runs.

These measurements preceded the change below. They exposed a loss
of caller identity even when the result was a plain string.

### Caller-specific results (HF-1445)

Suppose `route(name)` returns `name`. Two calls supply different
providers. Only the second result reaches an import. Routing the
union of both arguments to both callers admits an extra provider
and its child. Deleting the first call would lose imports it performs.

For a copy or a fixed one-field format, the transfer on a set of
alternatives is pointwise. If `F(S) = {f(x) | x in S}`, then
`F(A union B) = F(A) union F(B)`. The shared body can see the union
while each result receives its own image. This only factors the
value transfer. The body owns evaluation and effects, including
protocol calls on open inputs. Replaying those effects at each
consumer would put diagnostics at the wrong site.

At extent completion, index producers by value using the same
operation results that identify unresolved outputs at settlement.
Walk backward from the return within its region, with the region's
operation count as the bound. Retain a run of operation indices only
when it leads through unique copies or formats to one formal owned
by that function. Ambiguous frame names, multiple writes, joins,
cycles, captures, calls and generators keep the shared result.

One binding decision feeds both the body and the projected value.
Key the projection by location and destination. The destination
can receive several callees and must never feed their parameters.
An uncertain argument leaves the default possible. Prove a
required argument missing at the individual call, including implicit
receivers and expansions. A store through the frame joins the path
at the written location. A later alias cannot rewrite an earlier one.

#### What the comparison establishes

Fresh CPython 3.15.2 imports give the expected provider and child
sets. Each count includes both solver work orders.

| Comparison | Exact before | Exact after | Remaining mismatch |
| --- | ---: | ---: | --- |
| Call results | 8 / 40 | 40 / 40 | None observed |
| Arguments and frame writes | 8 / 112 | 96 / 112 | 16 extra from overwritten and nonlocal bindings |
| Selection | 16 / 80 | 24 / 80 | 32 extra from relays, captures and both unpacking forms, 24 missing from split, strip and the combined selector |

The controls include reading both results and importing during a
call whose result is discarded. Provider equality alone leaves
24 unresolved target observations in the binding comparison.
The full SQLGlot driver still admits 503 modules and omits all eight
Spark providers. The isolated one-field driver admits 511. Trace the
ordered relation between a selected element and its input before
extending the set of transformations.

#### Storage and work

The function record grew from 104 to 112 bytes on arm64. Of 12,265
functions on functools, 186 have a plan using 188 operation indices
in total. SQLGlot has 264 plans and 266 indices for 15,513 functions.
The two solves create 234 and 400 projected values respectively.
Neither driver exercised a projected formatting operand. The small
comparisons supply that coverage.

Read arguments from their existing run with a separate implicit
receiver. Copy one operand before a mutation can move the backing
array. Compared with materializing each nonempty argument vector on
the same call trace, this avoids 540,168 to 540,169 temporary vectors
on functools and 688,897 to 688,900 on SQLGlot. At 12 bytes per row
that saves about 7.71 and 9.91 MB of cumulative payload copies.
These counts measure neither simultaneous memory nor cache misses.

A census with the newest work first found a single reader on 834,963 of 843,624
watchers for functools and 1,278,448 of 1,291,611 for SQLGlot.
Store that reader inline with the known and pending cause masks.
A second distinct reader moves both into the flat link arena in
subscription order. Work still visits the newest reader first.
A late subscriber receives known causes immediately. Each cause
enters a computation at most once, including in cycles. Use dense
indices for watchers and dispatches. Only 71,155 of 717,795 and
125,289 of 1,043,421 possible shared value rows were active, so
shared computations use an integer map with no traversal order.

With the newest work first, the number of 16-byte links is exactly
the incidence count less the singleton count. On functools it fell
from 1,823,848 to 714,354 and on SQLGlot from 2,805,517 to 1,138,064.
Each notice grew from 8 to 16 bytes. The shared maps had capacity
for 114,688 and 229,376 entries. The change to reader storage alone
preserved the whole-image and per-module fingerprints, operation
counts and all 232 comparison outcomes.

The intermediate implementation with a separate link for every
reader raised peak allocation on functools in both orders. After
changing reader storage, both wall time and peak fell in all eight
paired comparisons against the predecessor with demand-driven
strings. Each driver used four pairs of fresh processes, reversing
execution order within each work order, on the same shared arm64
host with the `dev-fast` build of `value_flow`. Fingerprints ran
separately.

| Driver | Median elapsed before and after | Maximum live allocation before and after |
| --- | ---: | ---: |
| functools | 2.940 to 2.865 s | 654.48 to 635.83 MiB |
| SQLGlot | 4.885 to 4.596 s | 899.39 to 832.20 MiB |

The full drivers kept their module sets, import causes and unresolved
names. All 437 ordering controls agreed. These short measurements
cover discovery only. They do not establish a speedup for a linked
program or qualify the frontend switch.

### Indexed global writes (HF-1445)

A write to an arbitrary frame's globals can affect every module.
A read through that frame can also see a value written privately in
one module. Let `W[k]` join only the arbitrary writes to name `k`.
Each module cell takes its private inputs and `W[k]`. The arbitrary
read joins the cells. Feeding that read back into the cells would
copy one module's private values into every other module.

Allocate one source when the first writer arrives. Connect existing
cells then and subscribe later cells as they appear. New writers add
one input each, even when their values arrive later. Keep counting
every store event. For a name with *w* writes and *d* distinct cell
destinations, at most *w + d* edges connect the sources, write join
and destinations. Enumeration and downstream propagation add their
own edges. A wildcard still needs a cell in every module because
sealing checks it there.

Some operations observe a name without reading its cell directly.

- Materialize cells in publishers such as `builtins` and `sys`, and in
  escaped exporters with private star importers. Replay
  earlier names when a module becomes observable.
- Keep a held module as a witness for unseen stores. Refuse to prove
  absence from a missing cell alone when writes can reach it.
- Module enumeration shares a sink. Connect the write sources directly
  in either arrival order. Creating a cell in whichever module happened
  to enumerate first made the fingerprint depend on work order.

The two reverse indexes use dense name and module IDs. A tail column
selects a circular list of row indices. Separate successor and value
columns preserve registration order. Only unseen writes need the
module owner column. A cursor saves the first and last rows before a
callback. Appends can move the columns and change the old tail link,
but traversal stops at that tail. This removes the need to copy each
target list. The sparse set of written names keeps an ordered index
so new observers can replay it without scanning the entire symbol table.

In an isolated solve, each of 512 names had three writes and one
private reader across 513 modules. Half the readers subscribed before
the writes. The third input grew later. Every reader saw all three
values. New cells fell from 263,170 to 1,538 and edges from 1,052,687
to 5,647. The same trace at 64 and 256 names added 194 and 770 cells
respectively with the index. This measures the sparse case.

The two full drivers each had only three events for two names.
Comparing the two registration layouts with indexed writes held
fixed, the columns removed over 35,000 nonempty list copies per
functools run and over 46,000 per SQLGlot run. Full and per-module
fingerprints and operation counts matched between layouts within
each work order. Counts can differ between orders.

Four fresh process pairs per driver compared both changes together
against the preceding solver on the same arm64 host with `dev-fast`.
Each work order ran twice with process order reversed. All eight
pairs used less peak allocation. Seven finished sooner. An earlier build with a different private
type name finished sooner in five of eight pairs.

| Discovery driver | Median elapsed before and after | Maximum live allocation before and after |
| --- | ---: | ---: |
| functools | 3.052 to 2.966 s | 635.83 to 635.68 MiB |
| SQLGlot | 4.634 to 4.584 s | 832.20 to 831.92 MiB |

Module sets, absent names and import causes matched the predecessor.
All 437 ordering controls agreed. Caller results still matched CPython
in 40 of 40 cases, bindings in 96 of 112 and combined caller and
selector probes in 24 of 80. The provider gaps remain open. These
runs give little evidence of a general wall time improvement.

A separate diagnostic on the Flask compatibility driver stopped at
the first work boundary past 210 million offered words. It refused
the unfinished image. The 38 stores used two write sources. Set
storage already accounted for 2,479,294,400 bytes. Compare both
the word indices and bits after stopping. Count each full row and
each separately allocated pending row once. The first delivery
already shares its full row. Of 1,981,878,816 bytes in live row
capacity, 1,861,864,740 repeated an identical run beyond its first
copy. Runs of at least 256 words accounted for 1,818,667,008 of
those repeated bytes. Capacity includes unused space in each size
class. The rest of the reported storage covers free runs, spare
column capacity and row headers.

This snapshot bounds the opportunity to share immutable runs.
It says nothing about their lifetime or the cost of finding a
match. Keep delivery state per value. Measure divergence after
joins and the cost of copying a shared run on its next write.
Only the measurement build stopped early and compared contents.

### Ordered tuple assignment (HF-1445)

If two sequences differ only in order, their element unions are
equal. No selector can recover a position from that union. Keep the
existing tuple operands and project each alternative before joining
results. A fixed `Site::Tuple` proves all positions. The later
[ordered operand rule](#ordered-operands-in-sequence-displays-hf-1445)
also covers fresh expansions and immediately unpacked lists.

Before the change, functools reached 2,206 unpack operations with
5,456 positions. SQLGlot reached 2,495 with 6,060 positions. Only
208 and 251 had exclusively exact tuples. However, 732 and 796
included at least one such alternative. Rejecting every mixed input
would discard those known positions. The census counted 1,993 and
2,238 open inputs. It did not establish how often a possible item
store succeeds or which escaped lists actually change.

Use one watcher per unpack. Reserve a contiguous run of target
values, a separate iterator result for imprecise alternatives and
an optional payload for the starred list. No position needs a
separate watcher or its own vector. The producer and missing-result
checks share the output run. The iterator result and middle payload
can be empty. Neither is a required output.

For *p* leading and *q* trailing targets, an unstarred pattern
requires the exact arity. With a star, require at least *p + q*
operands. Deliver indices below *p* directly, indices from *p* up to
but excluding *n − q* to the middle, and the rest by distance from
the end. Use the source module's value base and the target module's
allocation site. Publish the list only after accepting an alternative.
A valid empty middle supplies a list. An impossible arity supplies
no assignments. A zero-target pattern still tests arity.

Keep the initial middle payload available through the list display
when a reader also sees unknown input. Other alternatives use the
existing iteration protocol and its effects. At settlement, check
missing positions together. A tuple can already have an allocation
when one of its operands raised. Check readiness before requiring
its assignment results. The original operand retains its diagnostic.
Both a missing name and a raising call exposed a secondary refusal
before this check. The handlers now remain reachable in both orders.

The combined selection controls improved from 24 to 32 exact
provider sets in 80 CPython comparisons. All eight new matches
come from ordinary tuple unpacking. On a separate matrix, 136 of
144 comparisons matched, up from 24. The 40 caller results and
96 of 112 binding matches held. Exact and starred tuples, nested
assignment, wrong lengths, empty middles and iterator effects have
direct and provider-only image tests.

The eight mutable-alias comparisons still produce extra providers
and an unresolved import target. Four also miss the stored provider
when the oldest work runs first. The newest work finds it. Joining
the complete mutable cell on every projected iteration exceeded the
50-second functools limit. Routing writes to open readers through
a separate per-object value recovered the provider but added 3,016
absent names on SQLGlot compared with the prior solver. Neither
experiment established an accurate mutable sequence model. Track
which writes reach a particular sequence and position before using
a list as evidence of order.

Four fresh process pairs per driver compared the two solvers on
the same shared arm64 host using the `dev-fast` discovery example.
Both work orders reversed which process went first. Loaded modules
and import cause counts agreed with the preceding solver. The absent
sets shrank by 109 and 113 names respectively. Full and per-module
fingerprints matched between orders for the revised solver.

| Driver | Median elapsed before and after | Maximum live allocation before and after |
| --- | ---: | ---: |
| functools | 3.349 to 3.637 s | 635.68 to 644.14 MiB |
| SQLGlot | 6.358 to 5.828 s | 831.92 to 832.33 MiB |

The revised solver finished sooner in three of four pairs for each
driver. The elapsed medians moved in opposite directions and all
eight pairs used more peak allocation. This change buys precision.
The operation, constraint and site widths stayed at 28, 32 and 16
bytes. The extra local values still require storage.

### Mutable reads between writes (HF-1445)

A second matrix compared 96 programs against CPython 3.15.2 in both
work orders. It varied the stored and selected index, the assigned
name, aliases, ordinary indexing and unpacking before, between and
after stores. All 192 observations included extra providers and
reported an unresolved target. Thirty-two also missed the required
provider and its import effect. A read between two writes to the
same position lost the prior provider in all 16 observations of
that position across both orders.

In 24 traced executions every store reached the allocation's cell.
All eight index reads and six unpacks used the aggregate cell. Ten
unpacks projected just the initial operands because the receiver
was already open. Neither source distinguishes the value at a
particular program point. In particular, a later store can pollute
an earlier index read.

Any precise rule needs the producer at operand evaluation, including
when a later argument rebinds a fast local. The operation stream
alone omits some handler boundaries and name deletions. Preserve
those cuts, check releases and reentrancy, and test opaque calls
with and without mutation before claiming exact positions. No list
semantics changed in the cycle work.

### Copy cycles in a region (HF-1445)

A copy reads one local value and writes another. Consider the last
edge of any directed cycle through at least two different values.
Its source already has an incoming edge and its destination already
has an outgoing edge. If no copy meets both conditions, the region
cannot merge any values. A singleton with a self loop needs no
merge either. Meeting the test is insufficient to infer a cycle.

Check those two facts while indexing the sorted operations. Each
local value has a pair of 32-bit stamps for the last region that
read and wrote it. Zero means unseen. The one-based region number
distinguishes adjacent and empty regions. No clearing pass or extra
edge vector is required. If an edge qualifies, replay the entire
borrowed region in its original order through petgraph 0.6.5
`DiGraphMap` and `TarjanScc::run`. Only the resulting components
authorize merges. Retaining the order preserves representatives.
The online solver still owns cycles created by later loads and calls.

The stamp table lives only during region indexing. It takes eight
bytes per local value independent of repeated copies. The two
largest tables requested 80,752 and 217,000 bytes. Building the
remaining graphs has expected linear cost. The dependency still
uses recursive search on candidates, so a long chain can exhaust
the stack even when no cycle is ultimately found.

On the shared arm64 host, 49 of 40,263 nonempty copy graphs on
functools and 87 of 54,744 on SQLGlot needed adjacency. The original
search emitted 55 and 95 merge pairs. Four rotations of the same
source builds compared the alternatives. Every variant had to
match all offsets and ordered merges. Mean milliseconds for region
indexing and cycle discovery in the dev-fast probe were

| Driver | Original | Replay to clear roles | Buffer copy pairs | Region stamps |
| --- | ---: | ---: | ---: | ---: |
| functools | 115.50 | 2.55 | 2.35 | 1.56 |
| SQLGlot | 155.84 | 3.56 | 3.29 | 2.23 |

This probe excludes sorting and final scratch destruction. Buffering
every copy duplicates space for repeated assignments. Replaying
regions to clear byte flags adds another scan. The stamp design
uses the existing operation storage and visits only candidate
regions twice.

The final implementation ran beside the old algorithm on the same
sorted inputs. All 183,309 region intervals and 150 ordered merge
pairs agreed in each work order. The separate full fingerprints,
per-module fingerprints, constraint counts and delivery counts also
matched the preceding revision. A test checks all 6,561 streams of
four edges on three values against transitive closure.

The table below measures separate processes running the full
`value_flow` discovery example on that host. Four pairs per driver
cover both work orders and reverse which executable runs first.

| Driver | Median before | Median after | Maximum live allocation, both |
| --- | ---: | ---: | ---: |
| functools | 3.003 s | 2.882 s | 644.14 MiB |
| SQLGlot | 4.350 s | 4.274 s | 832.33 MiB |

Seven of eight pairs finished sooner. All eight matched peak bytes
exactly after allocating the region boundaries at their known length.
A separate repeated-assignment control with 65,536 copies peaked at
62,522,219 bytes for each executable. The times are host observations
of one compiler stage. Product compile time and the Rust switch
require separate qualification.

### Sharing repeated set deliveries (HF-1445)

The solver still sees an ordered batch A for each edge. For a full
set F the new members are A minus F. Before first delivery the entire
result is pending. Afterward only new members join the previous
pending set. Two equal full sets can therefore require different
pending results. Keep the delivery tag and both rows per reader.
Count every offer, including a hit, and preserve the first opening
signal that exposes earlier members to the held sink.

The initial implementation retained one successful transition
per solver. Both old runs, the offer and the delivery tag had to
match. [Independent delivery histories](#independent-delivery-histories-hf-1445)
now separate the two transitions. In both designs wide runs
share their two column ranges. A separate column counts extra owners.
Two live allocations of at least 16 slots cannot start in the same
16-slot block. Shorter runs never consult that counter. The first
delivery borrows the full run without another owner. A duplicate offer
can leave a shared run intact. A write first detaches its own copy.
Dequeue, drain, cycle contraction and eviction release their own
handles. The last owner returns each range to its physical free list.

A narrow offer must never repeatedly copy a growing history. Consider
two recipients appending the same word in lockstep. If each append
splits the original and then rejoins both readers, copying becomes
quadratic. For a wide run longer than the offer, require identity
with the saved input and leave a logical owner behind. Check full
and pending separately. Evict a missed transition before counting
remaining owners. A saved result alone cannot justify another copy.

To see the amortized bound, charge a run of length L with r logical
owners L times max(r − 1, 0). A split spends L of this credit. Moving
a reader to the result while leaving a predecessor increases total
credit by at most the offer length per run. Comparing or copying a
shorter input costs at most the offer length or one block. This bounds
the additional sharing work. Inserting an early index can still shift
the rest of a sorted run.

#### Sizing the columns

Use two bits of the row length for the physical size class. The
32-bit object space has at most 2^26 word indices. A one-based
allocation offset leaves zero available for the first-delivery tag.
Both row headers measured eight bytes each, down from eight and
twelve. The class records a discount from the next power of two U
in quanta of min(U, max(16, U/8)). Every capacity exceeds U/2, so
in-place growth preserves the band. Growth that adds at least as
many positions as the old length chooses the closest adequate free
class in the band, or buys the smallest fit. Smaller increments
reserve through U. Up to four moves per band suffice within one
private growth interval. A detach starts another interval with its
own copy cost. When growing the backing columns, move the larger
current allocation first to reduce overlap between old and new
buffers.

The common price in [water-filling](https://web.stanford.edu/~boyd/cvxbook/bv_cvxbook.pdf#page=259)
suggested pricing each extra word moved against pool slots. The
[four classes per doubling in jemalloc](https://jemalloc.net/jemalloc.3.html)
gave one comparison point. The trace experiment used discrete choices.
It also enumerated undominated combinations of one, two, four, eight
or sixteen classes per band with exact-class reuse. With up to 10%
more words moved for growth, the best such plan used 97,067,432
slots on a Flask prefix and saved only 512 of 8,825,825 on SQLGlot
in Newest. This is an offline comparison for those fixed choices.
The online rule uses available spans and the observed growth of
each row. It has no workload-specific cut points.

#### Observations

The bounded Flask compatibility run stopped at the same work boundary
on both sides. Both refused an unfinished image after 2,019,778
steps, 210,188,503 offered words and 44,430,735 members fed. The
measurement counts the allocated capacities of the index and bit
columns, row tables, ownership counts, free lists and scratch buffers.
The physical movement count includes copies on detach and shifts on
insertion. It excludes internal allocator moves.

| Flask prefix | Before | After |
| --- | ---: | ---: |
| Pool slots in use or on free lists | 203,534,200 | 99,002,952 |
| Physical word positions moved | 439,553,619 | 333,749,781 |
| Set storage in bytes | 2,494,067,976 | 1,698,080,484 |

Across 421,018 reuses the stored input matched 39,656,577 offered
words. Recording successful transitions copied 33,444,265 offered
words. Detaching shared runs copied 32,876,480 positions, included
in physical movement above. The guarded prefix is diagnostic only.

In separate dev-fast discovery processes, four pairs per driver
covered both schedules and reversed the executable order. Six of
eight pairs ran faster. The medians on SQLGlot were effectively
unchanged. Peak deltas are candidate minus control.
The process-wide allocator measures the peak during image binding
relative to the live bytes on entry.

| Driver | Median before | Median after | Oldest peak delta | Newest peak delta |
| --- | ---: | ---: | ---: | ---: |
| functools | 2.703 s | 2.664 s | −123,908,312 B | +4,656,558 B |
| SQLGlot | 4.278 s | 4.279 s | −50,487,904 B | +5,101,522 B |

All four driver and schedule combinations retained their prior
whole-image and per-module fingerprints, causes and work counters.
An independent ordered-set model checked 13,373 offers across
4,096 events including merges, drains and delivery. The results
do not establish faster product compilation or a frontend switch.

A separate 76-comparison suite against CPython 3.15.2 covers operand
rebinding, deletion, dead handlers, evaluation order, calls, finalizers,
indexing and unpacking in both solver orders. The four literal controls
were exact. The other 72 included extra providers and 68 reported an
open target. In Oldest, four comparisons missed the selected provider and its
effect module on unpack after a call, including when the callee did
nothing. The earlier 336 comparisons
and these observations retained their prior results and diagnostics.
Proving which mutable value reaches a read remains open.

### Ranked insertion in sparse sets (HF-1445)

A gap is a missing word index in a sorted offer. Save its rank in the
old run and its position in the offer during the membership probe.
Use those positions only with that same offer. A pending row has a
separate probe over the fresh bits. A zero word and a match may both
disappear between probes. Empty rows need no ranks. The solver reuses
one flat vector of pairs of 32-bit offsets.

With h gaps, gap i lands at rank[i] + i, counting from zero. The old
words form h + 1 spans separated by the ranks. Equal ranks leave an
empty span. On growth, scatter directly to the new allocation. This
removes the reverse search and the second copy of the shifted suffix.

Within one allocation, moving the start left by k leaves span k in
place and shifts each span j by j − k. With f free positions before
the row and t after, the feasible stationary spans have indices from
max(0, h − t) through min(f, h). Choose the longest, breaking ties
toward the smaller index. Move leftward spans in ascending order and
rightward spans in reverse. Fill the gaps last.

A purely local choice can be quadratic even if all insertions come
just before one final key. When the best feasible span is shorter
than span zero, spend all remaining front space at once. Even the
last span moves left when f exceeds h. No front space remains until
a new allocation. This bounds the extra cost over shifting the suffix
to one full move per private allocation. Repeated inserts near the
front can still cost quadratic time.

Start each new run near the middle of its allocation. One bit in the
packed row reports whether there is room before the live keys. If
so, the last unused index there stores the distance back to the
physical base. Ownership counts and free lists use that base. The
logical start can cross a block boundary. Readers still take the two
contiguous slices directly. A shared row stays immutable until a
writer detaches. Write the new boundary only after moving old spans.

#### Cost of the alternatives

Record the solver's top-level set mutations and replay each trace in
all six orders of the three implementations. Check each external join
result, the offered word count and every final full and pending run.
These dev-fast medians in milliseconds include trace reads. They
exclude the solver producing the offers and its intervening reads.

| Driver and order | Reverse search | Ranks, fixed start | Ranks, movable start |
| --- | ---: | ---: | ---: |
| functools Oldest | 267.5 | 240.6 | 238.5 |
| functools Newest | 381.8 | 318.7 | 326.2 |
| SQLGlot Oldest | 487.3 | 423.8 | 434.4 |
| SQLGlot Newest | 832.2 | 622.6 | 601.7 |

The fixed start won two traces. Choose the movable start for the
lower movement on all four traces and the lower cost on the largest
one. SQLGlot Newest moved 53,313,080 word positions, down from
105,699,657 with reverse search. On the same unfinished Flask prefix
as above, shifts fell from 291,553,980 to 188,677,900 positions.
Including growth and copies, movement fell from 333,749,781 to
230,873,701 positions. The pool still used 99,002,952 slots. Rank
scratch added 8,192 bytes. Neither solver completed Flask.

For the same allocation and detach decisions, a fixed start with
direct growth would move 327,301,309 positions on the Flask prefix.
To bound what placement alone can save, let every in-place insertion
keep its largest span still, ignoring available space and the effect
on the next insertion. This optimistic bound is 221,559,647 moves.
The online rule captured 91.2% of the difference from the fixed start.
Eliminating much more movement would require changing which words
are delivered or how a run is represented.

The uninstrumented dev-fast discovery comparison rotated launch
order across three executables, then ran fresh pairs of the original
and selected executable. Both rounds used identical binary hashes for
those two builds. Each driver has six comparisons from the first
round and four from the second, evenly split across both schedules.
Take the median of the within-comparison wall time changes.

| Driver | Faster runs | Median change | Observed range |
| --- | ---: | ---: | ---: |
| functools | 7 of 10 | −1.29% | −22.15% to +9.49% |
| SQLGlot | 9 of 10 | −4.50% | −30.11% to +18.61% |

In the four fresh pairs alone, the median of the absolute times
rose from 3.174 to 3.250 s on functools and fell from 4.989 to
4.928 s on SQLGlot. Timing was noisy. The peak during binding
increased by 4,096 bytes in every comparison. Both orders preserved
the module lists, solver work, whole-image and per-module hashes.
The 412 provider comparisons retained their earlier outcomes,
including the missing providers. These discovery measurements leave
product compilation time and the frontend switch open.

### Ordered copy destinations (HF-1445)

When a value grows, send the new bits to its subscribers. A copy
that transfers nothing on registration may carry a later write.
In SQLGlot Oldest, only 369 of 801,757 registrations for reads of
the fallback cell changed the destination immediately. Skipping the
other registrations would lose that dependency.

Group destinations by source. The shape of the graph matters in
both directions. In that same run, 1,028,716 of 1,042,484 live
representatives had fewer than 16 destinations, including empty
rows. Yet rows of degree 16 or greater held 1,526,780 of the
2,552,293 live edges. A global hash set duplicated all keys.
Linearly scanning every row would make building a large row quadratic.

Each source now indexes two 32-bit fields, a slot and a length.
A nonempty row uses the smallest power of two C covering its length.
Rows of the same capacity share a flat pool. The first C words in
each slot hold destination IDs in insertion order. A delivery or a
depth-first search reads them backwards to visit the newest first.
Retiring a row returns its slot to that pool. The first free word
links to the next available slot. Watchers keep their own links.

Up to 16 destinations fit in 64 bytes of payload and need no
directory. Larger slots have 2C buckets after the payload. Each
bucket encodes zero for empty or a one-based position in the row.
Use 8, 16 or 32 bits, enough for every valid one-based position.
Triangular probing visits every bucket modulo 2C. There are at
least C empty buckets. A full row checks membership before growing. Growth
rebuilds the directory in the next pool and preserves the old order.
The directory is cleared on reuse. Even at low occupancy,
adversarial collisions can make a probe expensive. Growing each
backing vector by half limits retained slack across pools with
different peak lifetimes.

During contraction, keep the side with more subscribers, counting
both copies and watchers. The first wins a tie. Snapshot the recipients
of both differences before freeing the retired row. Push the survivor's
subscribers with the retired side's difference first. The stack delivers
the other difference first. A transfer uses the current representative
for both membership and storage. Leave existing IDs alone until traversal
resolves them. Two old destinations can now have the same root.
Collapsing them on read could change the delivery sequence. Transfers
do not replay initial registration.

#### Evidence and limits

An independent pair set checked 14,825,992 admission attempts across
both orders of functools and SQLGlot and the same unfinished Flask
prefix. Ordered reference rows agreed at retirement and at the end.
Each slot belonged to exactly one live row or one free list. The
four completed runs kept the earlier whole-image and per-module
hashes, causes and work counts. Tests exercise collisions, directory
width changes, slot reuse and two contractions before both differences
are drained.

Each dev-fast discovery median covers four pairs of uninstrumented
processes on a shared host. Both executable orders ran in both work
orders. The last two columns show the change in peak live bytes
during binding.

| Driver | Median before | Median after | Oldest delta | Newest delta |
| --- | ---: | ---: | ---: | ---: |
| functools | 3.950 s | 3.914 s | −24,479,916 B | −24,074,760 B |
| SQLGlot | 5.879 s | 5.615 s | −19,632,148 B | −26,298,398 B |

Six of eight pairs ran faster. The changes ranged from 10.04% faster
to 39.17% slower. All eight peaks fell by the same amounts as in the
previous build, which computed the same directory sizes by division.

On the unfinished Flask prefix, 142,901,940 of 230,873,701 word
moves came from later deliveries along edges for writes through
arbitrary frames' locals. The graph preserves this work. Both builds
refused the unfinished image after 2,019,778 steps. All 412 provider
comparisons retained their prior outcomes, including 272 strict
mismatches and 40 comparisons with missing providers.

The dev-fast `molt-backend --image` comparison used the SQLGlot
30.24.0 pipeline and a fresh store per launch on the same shared
host. Four pairs alternated executable order.

| Median | Before | After |
| --- | ---: | ---: |
| Peak resident memory | 980,264 KiB | 941,968 KiB |
| Wall time | 9.986 s | 10.487 s |
| CPU time | 9.828 s | 10.295 s |
| Binding time | 5.014 s | 5.315 s |

All four peaks fell. Wall time rose in two pairs and CPU time rose
in three. The earlier build also lowered all four peaks and raised
median wall time from 11.363 to 12.142 s. These development
builds optimize the graph and backend at level 1.

Each request attempted 503 sources and returned the same 675
unlistable imports, comprising 553 anchor, 78 export and 44 target
refusals. A separate pair with import tracing also agreed. No object
was produced. Linked performance and the frontend switch remain open.

#### What the layout changes

Let d be the number of destinations for one source. Reading a row
takes Θ(d) work in both layouts. The old list needed the previous
link to locate the next one. The new row computes one base address
and reads 4d contiguous bytes. For line size L and byte offset r
within the first line, a nonempty row spans ⌈(r + 4d) / L⌉ lines.
Cache misses depend on reuse and competing accesses. Target
lookups and the set operations they trigger can still dominate.

A short lookup examines at most 16 IDs. A long lookup takes expected
constant time under well-distributed hashes but can take Θ(d) probes.
At every growth from capacity C, at most C old IDs move. Summing the
powers of two gives fewer than 2d moves to build a row. Directory
rebuilds add a geometric series of insertions. With bounded expected
probe cost, admission is amortized constant time. Collisions can still
make a build quadratic. Sum this bound over the admissions themselves,
including transfers. A final row size hides earlier admissions
on representatives retired by merges. Subscriptions can
also be walked repeatedly as new values arrive.

Replay allocation, admission, retirement and delivery events from
both discovery orders. For each threshold, compare every insertion,
delivery and retired or surviving row against a pair set and ordered
vectors. The separate timed Rust replay rotates all five thresholds
through each launch position in both directions. These medians in
milliseconds cover ten replays per threshold with the trace in memory.
They exclude downstream joins, watcher work and cycle searches.

| Driver and order | Scan up to 8 | 16 | 32 | 64 | 128 |
| --- | ---: | ---: | ---: | ---: | ---: |
| functools Oldest | 20.93 | 20.65 | 20.52 | 20.90 | 20.93 |
| functools Newest | 23.49 | 23.20 | 23.40 | 23.45 | 24.00 |
| SQLGlot Oldest | 34.02 | 36.78 | 35.92 | 36.40 | 36.77 |
| SQLGlot Newest | 40.44 | 40.40 | 41.31 | 41.44 | 42.43 |

On SQLGlot Oldest, indexing above 16 moved 2,881,311 IDs on growth
for 2,580,333 admissions. The longest probe visited 18 buckets.
The 747,390 nonempty delivery scans spanned 759,371 lines counting
each scan separately. The largest row grew to 62,157 destinations.
Raising the limit to 32 saved 425,152 bytes of retained graph capacity
but more than doubled the short-row comparisons from 3,348,040 to
6,964,844. Lowering it to 8 cost 477,916 bytes. The fastest threshold
varied across inputs. Keep 16 until a different choice improves the
backend on representative programs.

#### Optimized backend comparison

The same SQLGlot request ran under `release-fast`, which optimizes
both the solver and backend at level 3. The shared arm64 host
reported 128-byte cache lines, six cores in one performance class
and twelve in the other. Use fresh stores and compare two successive
pairs in opposite launch orders. This gives six blocks of four runs.
Compare medians over all twelve untraced runs of each build.

| Measure | Before | After | Lower in |
| --- | ---: | ---: | ---: |
| Wall time | 3.851 s | 3.552 s | 9 of 12 |
| CPU time | 3.823 s | 3.531 s | 9 of 12 |
| Binding | 2.013 s | 1.782 s | 9 of 12 |
| Lowering | 1.734 s | 1.700 s | 7 of 12 |
| Peak resident memory | 973,176 KiB | 922,248 KiB | 12 of 12 |

The median wall time fell 7.75% and CPU time fell 7.64%. For a
check on drift, let A be the old compiler and B the new one. In
each A B B A block, compare √(B₂ B₃ / (A₁ A₄)) for each measure.
This cancels a linear drift in log cost within that block. All six
blocks improved on wall time, CPU, binding time and peak memory.
The binding to lowering time ratio also fell in all six. The phases
share memory and run at different times, so this last comparison
cannot isolate a hardware cause.

The development build's slowdown did not carry over to the optimized
build. All 26 optimized responses, including a separate traced pair,
agreed with their development counterparts on sources, refusals and
import diagnostics. The timing ends at refusal. There is no linked
runtime result or evidence here for switching frontends.

### Independent delivery histories (HF-1445)

Two readers can have identical membership even after one drains
its pending updates. Different sets can also need exactly the
same update. Requiring both rows to match loses both kinds of
sharing.

Write F for membership, P for the pending subset and A for an
ordered offer. The update is

    (F, A) → (F ∪ A, D)     where D = A ∖ F
    (P, D) → P ∪ D

Keep one reusable input and result per transition. A first
delivery borrows the full row. Later deliveries own a pending row.
Do not share storage between the two roles. Retain D with the
first transition even if the original reader needs only the full
result. A later reader can reuse the new full row and still need D.
A private merge uses separate scratch to preserve the difference.

Since P is a subset of F, D is disjoint from P. It introduces
the open marker into P exactly when it introduces it into F.
A duplicate changes neither. Each reader still gets its own
notification and can drain independently. Exact comparisons
establish reuse. There is no hash table or search over readers.

#### Work and space bounds

Apply the [sharing bound](#sharing-repeated-set-deliveries-hf-1445)
to each stream separately. Only the number of changed words in D
pays for comparing pending rows. That count cannot exceed the
number of words in A. The two witnesses together retain at most
four row handles. Saved offers, differences and scratch grow with
the largest batch, independently of the number of readers.

For a nonempty offer of m words against n stored words, let gᵢ be
the number of old positions skipped by search i. The cursor only
advances, so Σgᵢ ≤ n. Doubling and then binary search cost
O(1 + log(1 + gᵢ)) per probe. Concavity of log bounds the sum
by O(m + m log(1 + n/m)). That is a search bound. Moving a span
of k positions still costs O(k). A hit avoids the merge and its
shifts entirely, while an insertion in the middle of a private
contiguous run can still move Θ(n) positions.

#### Matched work

Count old positions copied on detachment, growth or insertion.
Each position carries a four-byte index and eight bytes of bits
in separate columns. This count excludes allocator moves, new
words and scratch writes. Capacity includes the row tables, pool,
owner counts, free lists and scratch. It differs from process RSS.

| Driver and order | Moves before | Moves after | Set bytes before | Set bytes after |
| --- | ---: | ---: | ---: | ---: |
| functools Oldest | 5,856,708 | 5,613,482 | 77,422,516 | 77,421,332 |
| functools Newest | 16,015,811 | 15,562,024 | 110,692,440 | 109,303,160 |
| SQLGlot Oldest | 15,579,346 | 15,353,693 | 118,404,296 | 118,401,416 |
| SQLGlot Newest | 53,313,080 | 51,153,892 | 168,621,036 | 166,240,220 |
| Flask prefix | 230,873,701 | 207,469,337 | 1,698,088,676 | 1,153,179,660 |

Both diagnostic Flask runs stopped at the first work boundary
past 210 million offered words. They refused the image after
2,019,778 steps and 210,188,503 offered words. Physical slots
fell from 99,002,952 to 84,218,416.
Column capacity grows in steps. Staying below a growth boundary
can save more bytes than the reduction in used slots suggests.
The 23,404,364 moves avoided account for 280,852,368
bytes of logical copies. This does not measure cache misses or
memory bus traffic.

The two histories also write more temporary data. Count 12 bytes
for each new or relocated position, eight for each updated mask or
insertion rank with its source index, and 16 for each scratch or
saved offer tuple including padding. On the Flask prefix the scratch
and saved offer buffers together wrote an extra 240,854,080 bytes.
The total across these six categories fell from 5,024,163,664
to 4,755,533,548 bytes, a 5.35% decrease. The four complete solves
also wrote less by this measure, with reductions from 2.69% to
4.92%. This model excludes reads, owner counts, row headers,
allocator copies and initial clearing of newly reserved capacity.

#### Costs outside the pool

The first implementation passed both scratch buffers to the same
operation and returned a borrowed slice. The optimized SQLGlot
comparison showed 2.77% higher median wall time and 2.20% higher
median CPU time. The retained implementation lets the history handle
only hits and admissions. A private merge uses its own scratch.
The merge clears its output even on a duplicate.

The same SQLGlot backend request ran in 12 fresh pairs with the
launch order reversed on alternate pairs. These are separate runs
against the original compiler. The paired column is the median of
the changes within pairs. The block column gives the median change across
six groups of four launches using the geometric ratio above.

| Measure | Control median | New median | Paired | Block | Lower in |
| --- | ---: | ---: | ---: | ---: | ---: |
| Wall time | 4.552 s | 4.660 s | −3.06% | −1.69% | 7 of 12 |
| CPU time | 4.431 s | 4.544 s | −0.65% | −0.22% | 7 of 12 |
| Binding | 2.336 s | 2.362 s | −0.62% | −1.77% | 6 of 12 |
| Peak resident memory | 936,984 KiB | 932,520 KiB | −0.57% | −0.33% | 8 of 12 |
| Peak during binding | 810,360 KiB | 808,456 KiB | −0.62% | −0.38% | 10 of 12 |

Timing was mixed on this shared machine. The ratio of the two
wall medians increased 2.37%, while the median paired ratio fell.
The six block changes ranged from −7.76% to +11.76%. Neither
summary establishes a speedup. All 26 responses including the
separate traced pair agreed on 503 sources and 675 import refusals.
No object was produced.

The development driver repeated each schedule twice per input
in opposite launch orders. Median wall time fell from 3.767 to
3.684 seconds for functools and from 5.690 to 5.576 seconds for
SQLGlot. Five of the eight pairs ran faster. Peak live allocation
during binding moved by the following amounts. The held-out json
case and functools Newest spent more bytes at peak.

| Change in peak bytes | Oldest | Newest |
| --- | ---: | ---: |
| functools | −1,184 | +244,054 |
| SQLGlot | −2,880 | −1,134,551 |
| json | +9,472 | +1,124,300 |

Both schedules preserved the named modules, causes and counters.
The completed functools and SQLGlot solves matched the previous
whole-image and per-module fingerprints. The same 272 of 412
strict provider checks still failed, including 40 with missing
providers.
The optimized Flask driver also ran without the diagnostic
work cutoff. Both schedules refused the unfinished image under
the 65-second solve limit.

### Ordered operands in sequence displays (HF-1445)

For `a, b, c = (*[x, *(y, z)],)`, the value demanded by `b` is
the second operand. Joining all three values first loses that fact.
The builder now walks the starred edges of fresh list and tuple
displays in source order. It emits each ordinary operand once, even
if that operand is itself a display. Empty expansions contribute no
positions. Iteration of anything else keeps the original starred
node and its protocol effects. The first such iteration ends the
proof of fixed arity. A known tuple prefix can still prove the head.

Call construction uses the same cursor. A syntax pass establishes
whether the entire expansion has fixed arity before evaluating
anything. If an inner spread is opaque, the builder evaluates the
outer display with its normal iteration sites and passes it to the
call as a spread. No operand runs twice. A call can observe the
effects of preparing arguments even when its result goes unused.

A tuple keeps its positions through aliases. A fresh list has
a shorter proof. Its only consumer must be a single destructuring
target of the assignment that created it. The unpack reads the
outer positions before any target store can expose the list.
A name, a chained target or a nested list lacks this guarantee.
`Site::ImmediateList` records the evidence on the existing operand
run, including an empty run. Both transfer paths and the checks
for failure use the same positions. General list reads retain their
mutation and iteration rules. A position still refers to an abstract
value, which can include several assignments to one local.

For *n* syntax nodes, *k* resulting operands and maximum expanded
depth *d*, the cursor visits each edge at most once per pass. Its
extra storage is O(*d*) pending suffixes, with no heap storage for
a flat walk. Traversal takes O(*n*) work. The builder reserves
space for the *m* top-level operands before expansion. Temporary
capacity is O(*m* + *k*), even when every expansion is empty.
The retained run holds *k* operand IDs. Wrapping two values
in *d* fresh spreads creates no intermediate iteration
operations or container sites for those wrappers. The syntax tree
and the work of evaluating the two operands remain.

In 64 programs, CPython 3.15.2 imported a named provider and its
effect module. Reversing two names changed both imports. Across
both work orders, exact comparisons rose from 16 to 80 of 128.
All 64 tuple and 16 direct list observations matched. All 48 list
reads through names or aliases retained extra providers without
an unresolved target. Neither schedule missed a provider on this
matrix. A separate set of 16 programs covered effects, errors,
rebinding, mutation, calls and empty expansions. Exact comparisons
rose from 8 to 20 of 32. Three oldest-first observations still lost
a provider and its effect module after iteration or a list store.
The preceding 412 comparisons were unchanged, including 272
mismatches and 40 with a missing provider.

A permutation check varied all six orders of three names, every
selected position, two spread shapes and four consumers. Tuple
reads, immediate list reads, call binding and starred assignment
matched all 288 observations. Nine further programs exercised
aliases, releases, callbacks and intervening stores. Three of
18 observations missed an import on both revisions. Reading an
attribute and releasing a local lost the required provider in
oldest-first order. Unpacking before and after an aliased store
lost the second provider in newest-first order. A finalizer on an
earlier target can change the list before a chained unpack.
The proof must therefore reach the individual read.

The following stress test isolated depth. Each file contained
128 two-target assignments followed by imports of the first
target. Both operands named the same provider, so both solvers
loaded exactly the same modules and import effects. Each level
wrapped the pair in another starred list or tuple. Medians cover
four fresh `dev-fast` discovery processes per revision per depth on
a shared arm64 host, reversing launch order within each schedule.
Peak means live allocated bytes, including the source trees.

| Depth | Solver ms before → after | Process ms before → after | Peak bytes before → after |
| ---: | ---: | ---: | ---: |
| 0 | 2.19 → 2.15 | 6.90 → 7.43 | 1,245,149 → 1,245,149 |
| 1 | 2.42 → 2.16 | 7.45 → 7.01 | 1,338,437 → 1,250,141 |
| 8 | 3.68 → 2.15 | 9.97 → 7.97 | 2,144,485 → 1,555,933 |
| 32 | 8.33 → 2.28 | 18.50 → 12.03 | 6,286,230 → 3,849,157 |
| 96 | 20.32 → 2.65 | 40.11 → 22.05 | 12,753,188 → 7,940,391 |
| 180 | 36.83 → 3.12 | 69.32 → 35.22 | 24,626,288 → 15,239,147 |

Depth 180 is a synthetic limit test. Flat process time rose in
this sample. In four development pairs each on functools and
SQLGlot, modules, cause counts and peak allocations agreed. Median
paired wall time rose 1.06% and 9.62% respectively. The held-out
json import kept 419 modules and the same peak allocations.

Twelve alternating pairs through the optimized SQLGlot backend
used fresh stores. Median wall time fell from 4.696 to 4.260 s
and CPU time from 4.175 to 3.865 s. Median peak resident memory
rose from 953,248 to 954,872 KiB. Ten pairs finished sooner.
However, median lowering time fell 13.50% as binding fell 14.17%,
and two of six balanced blocks were slower. These timings do
not isolate a benefit from operand traversal. All 26 requests,
including the separate traced pair, agreed on 503 sources and
675 import refusals. None produced an object. Both optimized
Flask work orders again refused the unfinished image under the
65-second solve limit.

## Call operands and provider demand (HF-981, 2026-12-27)

Construct one ordered argument run for all callees. Fixed-size sequence
displays expose positions directly. Opaque nested expansions retain
their own source sites and protocol effects. A dictionary display with literal
string keys exposes named fields. Repeated keys retain their original
position and final value, and overwritten value expressions still run.
For an expansion that can call user code, preserve the iteration or
mapping protocol even when another argument already binds the requested
parameter. The solver memoizes each protocol separately from unrelated
lookups and subscribes every caller to its effects.

Check a source call before connecting its arguments, return value,
imports or body. Index explicit keywords by name once and read the
formal slots and their defaults in declaration order. The receiver
occupies the first positional slot. The first positional slot filled
by keyword bounds every successful positional expansion. A mapping
can still supply named parameters beyond that bound. The final check
uses the same rules and can also prove a spread empty after convergence.

Argument evaluation and expansion protocols survive a binding error.
Wait for the first replacement default only when an omission can be
repaired. Resolve explicit keywords first. A default cannot make an
unexpected keyword legal. Positional defaults align from the right.
Keyword-only defaults select their own key. Reading the original default
dictionary exposes the same slots to writes through aliases. A projected return receives
a default only if no actual definitely supplies that slot.
Replacement code can leave the import target unknown.
The caller must retain that unresolved dependency. A separate caller
or escaped reference can still enter the same function.

A generated provider binding retains its destination and callable
identity. Acquiring by name can return a runtime entry without invoking
it. An optional acquisition can return `None` too. Prematurely opening
a known return value can make it escape and request a module the program
never calls. For a named argument, an explicit keyword rules out every
mapping expansion as a second source in a successful call. An immutable
tuple with a known first slot supplies just that slot. For a dictionary
of key/value pairs, project the requested field and stores through
unknown keys. A dictionary with pending stores retains the original
watcher ids. Its first named expansion activates those stores and the
initial fields. Later writes go straight to key cells. A packed keyword
also reaches the aggregate cell used by projected item access.

A keyword pack indexes each forwarding call with two adjacent runs of
integers. The first holds sorted explicit names and the second holds
the original mapping sources. Each new call visits only observed keys.
A newly requested group of names visits earlier calls. Each mapping
can supply the requested fields left after excluding explicit names. A later call can admit a key excluded at an earlier
one. The result must be the same whether the call or the field reader
arrives first. Named parameters consume their keywords. Positional-only
parameters leave the key in the pack. Writes to the pack itself still
reach its readers.

A positional pack records possible first values and possible emptiness
separately. Consume fixed parameters across consecutive operands and
known-length tuples before selecting the head. A tuple with a spread
after the first item guarantees a head, but its length is uncertain.
At an uncertain split retain the aggregate values and use the count
of definite positions to rule out empty packs. Only a possible empty
pack admits the next positional argument. A call from unseen code admits
both an open head and an empty pack. The aggregate remains available for general iteration.
A projection on an already delivered value uses the solver's catch-up
queue, so a flat list of spreads takes no recursive stack per spread.

An empty expansion can leave the required parameter unbound. Check all
remaining candidates after the fixed point before concluding that a
call cannot return. Mutable sequences and unknown packs can still
overestimate possible arguments.

When a source initializer runs through an open receiver, its explicit
container argument keeps the original allocation identity alongside
uncertainty. A read-only copy loses a store read by the caller after
construction. A write can also reach an expansion in the initializer
itself. Preserve both. This remains a context-insensitive analysis, so
two calls sharing a formal can contribute to the same result. Connecting
all later stores to every ordinary iteration pulled extra dependencies
into the 419-module probe. Keep the first-argument and named-argument
queries distinct from general iteration.

### Wide calls and expanded import names (HF-1445)

After the first positional spread, each remaining positional value can
reach the same interval of formal slots. The first explicit keyword
inside that interval bounds it. Include the surplus pack only when
there is no such bound. For S inputs and P destinations, choose the
smaller of S × P direct copy edges and S + P edges through a shared
value. Only the input run determines the shared value. Each callee
selects its own destinations. The ordered pack head and the protocol
effects of each expansion stay independent.

At convergence, ask about positional and mapping expansions separately
when a required slot still depends on them. Inspect each mapping root
once and retain only distinct candidate dictionaries. An open mapping
can supply any name. A single exact dictionary needs one lookup.
Multiple dictionaries build a shared index as queries arrive. The
solver walks set bits directly without allocating member lists.

For a catalog import whose leading parameter names the module, retain
a concrete name supplied through expansion alongside the unresolved
target. The ordered projection uses the callable's keyword eligibility.
An empty positional pack can pass the request on to a keyword pack.
In a two-call relay CPython 3.15.2 imported both requested modules.
Both work orders previously lost both names and now retain them.
Expansion can still leave the level, package and fromlist unresolved.

The following measurements use the filesystem `value_flow` image
example on macOS arm64 with Rust 1.100.0 and the `dev-fast` profile.
The function returns its last formal. The call supplies one variable
holding a single-element tuple through each of N spreads. The result
names an import. Each median includes three interleaved pairs per work
order against `275c5fe90f51`. The peak is the largest live allocation
count in bytes reported by the example above its starting level.

| N | Median solve before | Median solve after | Peak before | Peak after |
| ---: | ---: | ---: | ---: | ---: |
| 64 | 2.19 ms | 1.55 ms | 576,251 | 462,302 |
| 512 | 52.29 ms | 4.79 ms | 10,639,225 | 1,292,986 |
| 2,048 | 1,108.96 ms | 28.02 ms | 165,404,831 | 4,140,138 |

At 2,048 the positional transfer falls from 4,194,304 candidate
edges to 4,096. The complete solve improved by about 40 times in
that case. A separate 2,048-key forwarding run took 10.56 ms before
and 8.13 ms after, with a 40,992-byte higher peak. A call combining
2,048 explicit keywords with a mapping took 20.35 ms before and
21.45 ms after. These are solver measurements. Product compilation
time and the public frontend switch remain open.

SQLGlot, functools and JSON kept the same module lists, absences,
unresolved sites and bottom diagnostics in both work orders. Alternating
the binaries twice per order gave 11.83 to 10.56 user CPU seconds for
the three images together in the default order and 13.19 to 13.15 in
reverse order. Concurrent builds made wall times noisy. SQLGlot alone
took 5.15 to 4.46 seconds in the default order and 7.15 to 10.72 in
reverse order. This comparison establishes no application speed target.

### Sparse keyword projections (HF-1445)

An expansion of M dictionaries into P named parameters used to install
M × P readers. Even a missing name allocated a cell. Instead, one
validated call stores a sorted run of eligible name and destination
pairs. A single destination fits in its reader. Positional commitments,
explicit names and the caller's return projection are resolved before
sharing. Each original mapping still runs its own protocol.

* For a sparse dictionary, replay existing fields and subscribe to new
  ones. Look up each field in the run. For a dense dictionary, probe the
  requested names directly. A reader switches to direct probes once new
  cells have cost it a full run of lookups. An absent name has a waiting
  list until the first write. A read cannot manufacture fields that
  would make another reader switch.
* A pack projects each field once. Every reader subscribes to the
  field's effects. A forwarding call and projection refer to their
  original runs by index. The call's explicit names exclude both values
  and effects from those mappings. Unknown entries reach the eligible
  destinations through a balanced tree of intervals. Reuse whole
  intervals across calls and subdivide only where an explicit name can
  intervene. The first and last field identify an interval because a
  field belongs to just one projection. The tree depth is logarithmic
  in the number of selected fields.
* A dictionary's original key expressions share their effects with all
  interested readers. A delayed write keeps the effect owner of the
  original store. If unseen code holds a dictionary, it can supply a
  name for which no cell exists. Its unknown entry stays open.
* At convergence each remaining dictionary contributes at most one new
  cell to the index per query. Check the requested name directly until
  the index covers that dictionary. Record its last live field before
  retiring the cursor. This bounds the indexing work for each object by
  the smaller of its cell count and the number of queries.

The same file image example and profile as above used three alternating
pairs per order against `ef65dd8343bc` on Apple arm64. The table gives
medians across both orders and the largest observed live allocation
above the initial level. Each case uses 1,024 distinct one-key
dictionaries. The first two pass all dictionaries at once. The last
calls a relay once per dictionary with an explicit argument and
optional destination slots. CPython 3.15.2 supplied the expected
import and the other fields carried a different name.

| Call shape | Earlier solve | Current solve | Earlier peak bytes | Current peak bytes |
| --- | ---: | ---: | ---: | ---: |
| Direct | 1,699.11 ms | 21.88 ms | 454,953,589 | 8,172,542 |
| Through a relay | 1,305.15 ms | 19.83 ms | 207,206,120 | 8,600,827 |
| Repeated relay calls | 1,309.61 ms | 25.90 ms | 209,334,665 | 9,880,092 |

The direct case reduced 1,048,576 mapping readers to 1,024. With 2,048
explicit keywords and a mapping, the median was 18.84 ms before and
18.13 ms after. Forwarding 2,048 explicit keys took 7.65 and 6.10 ms.
These are solver measurements. The earlier and current binaries
produced identical module lists, absences, unresolved sites and bottom
diagnostics for SQLGlot, functools and JSON in both orders. Two
interleaved pairs per order took 10.65 and 10.88 median user CPU
seconds for the three images in the default order and 10.76 and 10.59
in reverse. This comparison shows no general application speedup.
The expanded level, package and fromlist can still be unresolved.

### Expanded import arguments (HF-1445)

On 2026-12-30 the Rust solver began binding all the roles in the catalog
signature at the call. For example, `__import__(*a, *b)` with
`a = ('xml', None)` and `b = (None, ('dom',), 0)` requests `xml.dom`
through the fourth position. Losing that position can leave the child out
of the image even when the import itself is reported as unresolved.

At a spread the solver shares one ordered prefix per call, next operand
and occupied width. Copy edges carry later values to the same slots. For
`s` spreads and arity `a` there are at most `(s + 1)(a + 1)` such states.
Only accepting widths issue requests. Excess arguments, missing required
arguments and duplicate bindings can prove a call error after all alternatives
settle. Iteration over an immutable tuple reads its original slots. Its
elements still escape and can change. The test with 4,096 spreads exercises
the worklist in both orders.

A forwarded pack has separate witnesses for a first element and for an
empty call. A mutable mapping may omit a named argument. An unknown
iterable can put the suffix at several offsets. Retain the positive
providers and keep the target open in those cases. For relative imports
read `__package__`, the parent of `__name__` and the name itself for
a package with `__path__`. These reads alone cannot prove the effect of
`__spec__` or later writes.

On arm64 macOS, against `39e828542b`, the isolated discovery comparison
matched the CPython 3.15.2 child module set in 24 of 25 programs, up from
7. Programs missing a child fell from 14 to zero in both work orders.
One forwarded call still included an extra child. Unseen code can call
the function again with an empty pack. The site stays open.

Seven programs previously refused by `molt-backend --image` produced
objects with cold and ready stores. The linked ready objects matched
CPython output, including 193 and 827 after swapping the possible
children. Seven other probes with globals or mutable arguments still
reported a target. SQLGlot still refused with 503 modules and the same
672 blocking diagnostics. In the separate discovery runs SQLGlot,
functools and JSON kept their loaded and absent names in both orders.
Open and native site observations fell by 206 and 7 for SQLGlot and
168 and 6 each for functools and JSON. These counts measure discovery
precision. Application speed and the frontend switch remain open.

## Sparse object sets and cycle search (HF-981, 2026-12-27)

In an optimized arm64 sample of the SQLGlot pipeline, equality of set
slices was the largest leaf. A separate counter build counted 32,402,582
input words to joins. Cycle detection compared 487,859,670 equal word
pairs on vertices already visited during the same search, 110,380,565
on previously tried edges and 7,337,280 on self edges. Another 333,686,663
matched on other equal candidate vertices within searches.

Resolve representatives first. Skip self edges, sinks as sources and
already searched pairs. An unequal pair can become equal later, so
record a pair only when the search starts. Within one depth-first
search no set changes until contraction, which ends that search.
The traversal marks both successful and failed comparisons. A later
search can skip a vertex once every outgoing copy path below it is
known to be acyclic. Reserve one generation in the same visit column
for this proof. Mark leaves as well as their proved parents. Adding a
new edge from any marked vertex or changing representatives invalidates
the proof generation. Changes in payload alone leave the graph intact.

An unequal child stops the equality search. The solver can still prove
that child's row if every destination is a leaf or already proved.
These extra reads across the search cost at most the width of the
starting row. They never mark an unresolved successor visited. A failed
proof disqualifies its active ancestors while independent siblings can
still qualify. Clear all marks before reusing a generation on wrap.
Preserve edge order, cancellation checks and the order of merges.

The set pool stores aligned 32-bit word indices and 64-bit bitsets in
two columns. They use one row, free list and relocation range. A
`WordRun` borrows both slices from `Sets::full` or `Sets::delta`.
A search reads just the index column. Equality compares both slices
exactly. This removes four padding bytes from each 16-byte pool slot
on arm64. Delivery buffers still carry pairs so subscribers can mutate
the pool. A monotone cursor brackets gaps by doubling. Merge existing
bits in place and move each old span at most once when opening gaps.
The full and pending runs can have different holes. Only bits new to
the full run enter the pending one. Neither the split storage nor the
visit generation changes the members, their order or the facts that
enter a fixed-point fingerprint.

## First delivery and delayed readers

Before first delivery a value has one sorted run. All of it is pending until the first
dequeue. Thereafter only fresh members enter a separate pending run.
Draining the allocation inventory releases its runs. Merging cycles
preserves both sides' distinct histories. Snapshot the recipients before
joining an edge, since a merge can relink them. A queued reader can
survive another merge. Resolve its current representative at delivery
before deciding whether the receiver is open. Reading the retired row
incorrectly enumerated keys in the three-value regression.

A registration owns one immutable receiver and rule in insertion order.
Its index names the subscriber, including after a merge. Every requester
subscribes to its effects. Only the first request installs the links and
receives prior facts. The effect origin is scoped to the current watch,
shared computation or dispatch. The solver accounts for offered words
and delivered members even when it shares storage. The set test exhausts
4,096 histories of overlapping and disjoint words on two values.

The diagnostic compares actual native import requests and unresolved
effects, all known global writers including write-only names, and image
totals. A modeled native can run before an open value absorbs its input.
Such visits belong in the work report. For example, only one schedule
visited `constant.__or__` while solving the file that imported `functools`.
Changing the production queue to newest first also reversed the reported
failure for two consecutive `__import__` calls to denied providers. Both
source orders reproduced it. Keep the original queue and stop at the
first provider failure. All four refusal controls match the original
backend. The successful-solve comparison alone missed this defect.

On 2026-12-27, matched Darwin arm64 dev-fast `--image` processes against
`bd5395f276` used the same pinned CPython 3.15.2 Lib, request bytes per
mode, runtime and program in each pair. Times include backend startup
and response. Rust compilation, linking, execution and the extra
full-trace controls are outside the warm medians. Each arm had its own
cache and one warm-up. The peak is the median of per-process stage highs.

| File | Pairs | Wall before and after | Peak KiB before and after |
| --- | ---: | ---: | ---: |
| Import `functools` | 5 | 3382 and 3105 ms | 771,920 and 747,312 |
| Corrected `unittest_mock_protocol.py` | 5 | 3586 and 3257 ms | 776,592 and 740,624 |
| Import the running module and a local helper | 6 | 514 and 497 ms | 71,984 and 71,744 |

The mock input is the HF-1243 candidate from tree `1ce2db795e8a`.
It awaits the invalid autospec call. It is a calibration input only.
The separate native differential exited 1 on import of `_sre` through
`asyncio` before reaching the assertions. The repository fixture and
its failing gate remain open for the provider work.

The first two rows time refusal. Each gave 649 required refusals and
zero objects. The trace arms agreed on all 388,849 and 395,095 import
observations respectively. The two work orders agreed on both programs
and the relative-import control. The independent CPython observer
covered `functools` and the relative import. The mock probe still
lacks providers for `_interpreters`, `_missing_stdlib_info`, `_sre`
and `grp`, so the combined coverage command exits unsuccessfully.

The helper emitted 16 objects with one digest. Four linked executions
matched CPython. Its small timing difference is inconclusive.
Publication took 423 ms of 497 ms. In one warm
control, 113 machine-code hits left 305 ms in IR passes and 143 ms in
Cranelift. The archive plan already validates object commitments before
planning. The next measurement isolates that work on a whole object.

## Standalone object reuse (HF-908)

**Removed on 2026-12-30.** The native Cranelift object route keeps no whole
object. Such an object answers only an equal program, and the
[build record](build_early_cutoff.md) answers that before a compiler starts.
One object per program also filled the store that holds the bodies, and a full
store refuses new ones. The compiled bodies of local TIR, terminal TIR and
machine code are the reuse of this route. LLVM still keeps its own objects.

What it gave on 2026-12-27, arm64 macOS, dev-fast, against `ad5ed0a38a`: an
equal program of one helper went from 450.04 to 126.44 ms and from 69.92 to
36.09 MiB peak. A second one went from 440.42 to 124.60 ms. An edited program
gained nothing.

The admission that it required stays:

1. Resolve the complete application before pruning. Reject duplicate
   targets on one call, out-of-document IDs and non-reference callees
   before committing bindings.
2. Admit the remaining program, declarations, slots and runtime symbols
   before emission. A failed runtime selection stays failed for that
   request. A new request can admit repaired bytes.
3. The image owner rechecks held sources and publishes exclusively.
   Rows never claim an object producer.

### Reuse before body decoding

Proposed extension for HF-908. The [Zerolang study](optimization_evidence_registry.md#zerolang-as-an-independent-reader)
separates reuse of compiler work from evidence about linked bytes. Its
[leaf cache](https://github.com/vercel-labs/zerolang/blob/c2748309dd1e8d1a42b8500b46cbcc46ee5aa546/src/verify/leaf-cache.ts#L120) distinguishes local code from
code that observes its placement or environment. Calls, nonlocal branches,
RIP-relative reads and address formation can require context. It pins
**every supplied nonempty read-only region** within bounds and skips reuse
on overlap with code or excess input. The [lookup](https://github.com/vercel-labs/zerolang/blob/c2748309dd1e8d1a42b8500b46cbcc46ee5aa546/src/verify/index.ts#L475)
already has decoded instructions, bypasses ABI contexts, contracts and
waiver windows, and rechecks the regions on a hit. A cached oracle count
can therefore describe prior work. Instrument actual invocations.

At `a31e2f4c4e`, the native archive's versioned local summary retains
call positions and opaque effects. The initial graph can reuse the local
classification after revoking written rows. It resolves targets against
current body availability, preserving deferred polls and duplicate sites.
Restoration still decodes optimized TIR and checks positions. A summary
present during graph construction can also come from this very build.
Count neither case as a body left unopened.

The [v51 function cache](../../runtime/molt-ir/src/tir/serialize.rs)
checks the ordered callee symbols against the current document before reading
the header, value types, operations or local call summary. A missing symbol
refuses the entry. A match only admits decoding. Check the number of symbols
and the sum of block lengths against the packed stream, relocate each
operation into its final block, then verify the function and summary positions.
Editable JSON keeps the named records. Prepared keys include the format
version. Terminal keys include the input wire digest, and a pinned archive
must check the embedded version even when the parent skips decoding.

On 2026-12-29 an arm64 macOS `release-fast` replay used 1,169 distinct
v50 cache bodies from the local store, with 793,962 operations including
terminators. The v51 reader and writer preserved the canonical text for
each body. The control was `7fa54064e4`. Each of four processes in ABBA
order ran one warmup and five timed passes over resident bytes. Medians
exclude build, file access, outer cache checksums and application planning.

| Work per pass | v50 | v51 |
| --- | ---: | ---: |
| Restore and verify all bodies | 329.05 ms | 309.50 ms |
| Refuse all 291 callers with an empty symbol table | 141.21 ms | 0.102 ms |
| Encode all bodies | 115.84 ms | 115.93 ms |
| Bytes requested from the allocator while restoring | 656,181,717 | 517,240,029 |
| Bytes requested while refusing | 175,614,195 | 150,319 |
| Encoded bytes | 53,702,306 | 53,705,736 |

Allocation totals count requests including reallocations in a separate run.
Measure peak memory independently. The refusal case forces every provider
to disappear. Its frequency on installed edits is unknown. A successful
restore still reads and verifies every operation.

The [terminal pass](../../runtime/molt-passes/src/tir/drop_phase.rs) distinguishes
two ways to retain a native archive body. A **restored** record replaces the
finalized graph in the parent. A **published** record shares its immutable
buffer with the archive while the new graph is still available. Publication
saves the parent's second encoding and dependency walk. It cannot claim a
cache hit. Both use the current symbol table, frozen linkage and observed call
ABIs. Keep private clone references, dump requests and refused records on the
materialized path. The worker still decodes and verifies the object input.

Charge both kinds to the existing wire budget by allocated capacity. A later
restore that fits can displace fresh buffers while their graphs are live.
A restore too large to fit even then leaves those buffers alone. A memory-only
write cannot supply a publication. The [archive edit regression](../../runtime/molt-backend-native/src/native_backend/simple_backend/terminal_partition.rs)
checks cold, warm, edited and unbound inputs against the worker bytes. Use
the parent timing line to count each origin separately. Keep installed
application latency and peak memory as independent acceptance criteria.

The addressed native archive reader can also leave an oversized source
closed when the original body was indivisible under the current operation
limit and entry role. Check that proof before rebinding the role. A split
stub's smaller size cannot establish it. A name collision can disappear
after an unrelated edit, so it requires replanning. The local TIR miss
still opens the deferred body. Source admission and optimized TIR decode
are separate counts.

Molt can decide earlier because it produces the program. At the point the
compiler consumes a binding, record the resolved member and the exact
answer used, including absent members, slot or writer assumptions and
observable effects. Retain the summary with the existing addressed unit.
Use the same typed answer for specialization, invalidation and explanation.
Do not rediscover dependencies by scanning machine code or by serializing
another copy of every function.

1. Admit current sources, provider topology, declarations, callable ABI and
   producer settings. A broken current input still fails admission.
2. For an unchanged addressed unit, compare the retained dependencies
   against current answers before opening the body. A different provider
   may give the same answer only if identity and initialization order are
   unobservable under the recorded contract. Keep duplicate support until
   the last equivalent contribution disappears.
3. On missing evidence, a changed answer or unknown effects, replan the
   affected unit and its conservative dependency closure. Propagate further
   only when observable answers change. Preserve the full existing key
   until the summary proves every omitted dependency. Reuse parts only at existing independently
   emitted boundaries.
4. Restore code and late facts together. Recheck held inputs before
   publication. Rebinding a relocated symbol can invalidate linked evidence
   even when the relocatable object remains reusable.

Falsify with an unrelated sibling edit, a new writer, an absent name becoming
present, one then both equal providers withdrawn, and recovery. Compare each
retained result with a fresh build including refusals and observable effects.
Count bytes actually decoded, functions planned, jobs emitted and peak memory
alongside end-to-end edit time. Reject a smaller scan count that hides
equivalent decoding or slower applications. Keep the
[existing product controls](../spec/areas/perf/0008-benchmarking.md#4-generated-code-quality).

### Binding a complete image in place

When Rust owns the whole document, the function table already contains
the declarations in order. Collect only the uses needed to resolve them.
Validate the complete program before applying the bindings in place.
That skips encoding and hashing bodies for an addressed lookup, copying
headers and keeping link and callable summaries that no reader needs.
Retained or shipped bodies still need those identities. Both paths use
the same resolver for callees, publications, slots and builtin loads.

A symbolic input must carry neither a resolved callee nor a builtin
identity from a previous registry. The latter can survive withdrawal of
a builtin even though wire encoding hides the stamp. Check the in-memory
operation on re-entry. The regression withdraws the proof for `len`.

The image supplies the complete slot count from its owner table. A
partial request adds only the installs in the compiler's text. The
resolver checks slots after registry packing and cross-body references
before runtime symbol admission. This can change which error appears
first on a multiply invalid request. No failure publishes an object.
Complete programs reject duplicate owners before pruning. Split
partitions still coalesce their repeated declarations.

On 2026-12-27, the same arm64 macOS dev-fast protocol against
`2bbfefff9e` used two empty caches and seven alternating warm pairs
per input. Assembly adds `program_us` and `open_us` because resolution
moved between those timers. Publication still hashes the resolved
contracts for object reuse. The digest writer batches small writes.

| Input | Warm wall median ms before / after | Warm wall maximum ms before / after | Warm assembly median ms before / after | Warm median peak MiB before / after |
| --- | ---: | ---: | ---: | ---: |
| Local helper | 126.12 / 106.09 | 131.71 / 108.61 | 28.20 / 10.24 | 36.08 / 35.84 |
| Local square | 125.62 / 103.11 | 133.13 / 105.25 | 27.98 / 10.27 | 36.02 / 35.73 |
| Chain of 28 imports | 146.99 / 118.32 | 152.43 / 123.50 | 35.19 / 13.14 | 39.94 / 39.45 |
| `bench_fib.py` | 127.18 / 104.88 | 128.75 / 105.49 | 28.47 / 10.41 | 36.48 / 36.44 |

Each input produced one object digest across 18 runs. All 24 linked
runs matched CPython 3.15.2 on status, stdout and stderr. The edit,
revert, failed runtime admission, exclusive output, corruption recovery
and rows-to-object checks also passed. Cold samples ranged from 1.53
to 1.87 s with most time in publication. Qualify installed archives
and output-changing edits separately.

## Native imports from admitted members

A runtime entry has two names here. The ABI declares a symbol such as
`molt_object_reduce`. Lookup supplies a method with a defining class,
such as `object.__reduce__` even when read from a list. Match both at
solver construction using the generated declarations. A read can bind
a method. A call or escape activates its roots once. Consume the pending
requests before loading sources, retaining the identity for later
operands beside an open value. A provider must establish the member.
A list row can name the defining class without supplying a separate
object row. With an open receiver beside the list, dropping that row
lost the import in the oldest-first run. Both orders now retain it.
An absent row in a partial inventory cannot prove an attribute missing.

Provider reuse shares an answer. The obligation belongs to the use.
A caught import can observe absence. An activated runtime import needs
a source even on a cache hit. A namespace may supply a package parent
but cannot implement the requested runtime module. The diagnostic
oracle joins observed operations to ABI declarations independently
and checks the exact native and root pairs against the sealed image.

On arm64 macOS with 4,133 member rows from CPython 3.15.2, all six
controls agreed across work orders on providers, live bodies, import
causes, reads, writers, open natives, roots and totals. The controls
were a direct call, alias, inherited call, descriptor read, list call
and an unrelated Python function with the same name. Five passed the
CPython trace comparison. The list call raises `TypeError` on CPython
and was used only for order comparison. The read alone reached 419
modules in this inventory. An unmodelled native can observe published
globals and invoke the method. This remains a precision failure.

**The product boundary remains open.** With the real SDK, `--image`
admits builtin functions at startup and lacks the object member rows.
Both `object().__reduce_ex__(0)[0].__name__` and the unbound alias
`f = object.__reduce__; f(object())[0].__name__` print
`_reconstructor` on CPython. With the expressions printed, the linked
Cranelift guests built six modules and failed on missing `copyreg`.
A third guest failed on the same import when `print(42)` called a
replacement `sys.stdout.write` that invoked the saved descriptor.
A plain replacement writer, a class override, a rebound name, a
method read followed by printing 42 and a plain print matched CPython.
Assigning the dependency by spelling or inventing an implicit member
made unrelated controls reach 419 modules and 649 required refusals,
including a user override. Both experiments were rejected.

Before the switch, publish positive builtin type and descriptor facts
from the runtime, separately from inventory completeness. Account for
rebinding, computed selectors, callback escape and class overrides.
Require all three linked calls, the read and override controls, an unknown
selector and provider withdrawal and recovery on native and Wasm.
Do not reinstate the old graph to supply missing rows.

### Native member evidence and exact operands (2026-12-27)

A builtin publication identifies a value or a callable. A type member
identifies the receiver, defining class, selector and read behavior.
Neither producer certifies the absence of other attributes. Conflicting
read modes on one definition refuse the image before reading sources.
A result with several possible receiver types visits distinct definitions
in domain order and keeps the unknown effect for missing alternatives.
This matters for `set` and `tuple`, whose reduction methods differ.
The old union kept whichever declaration came last.

The ABI generator reads one inventory for the runtime and compiler.
The registry fingerprint binds public selector spellings to their entries
and roots. Rust resolves a symbol on demand and consumes its static root
slice once per solver identity, marking the entry active before recursion.
An object made by the previous compiler and linked with the changed runtime
exited 70 at registry admission before running the program.

Discovery and expression facts share bounded addition and unary scalar
evaluation. Only exact literal operands can bypass operator dispatch.
The native `--image` path previously refused
`__import__('he' + ('lp' + 'er'))` as an unknown target. It now loads
`helper` and the linked guest prints 42. On arm64 macOS with CPython
3.15.2, the missing-module handler, signed defaults, bytes, wide integer
sum, effectful operand and user-defined unary and reflected operators
also agreed. All six member probes agreed between solver orders. Five
had CPython trace coverage. The exceptional list call still lacks
traceback providers.

This leaves HF-1445 open. For `pass`, native and open import observations
fell from 894 to 892. The two removed native effects were signed defaults
in the builtins facade. There are still 682 observations in `sys`. With the
current startup inventory the bound, aliased, replacement-writer and
computed-selector guests still fail on missing `copyreg`. Explicit
`copyreg` and `functools` each reached 419 modules and 649 refusals in
that run. The [December 28 replay](#import-cause-storage-and-order)
measured 648 refusals in both after the keyword binding correction.

### Large turns in the Flask solve (HF-1606, 2026-12-31)

**Status: measured at `5c03d0aa9d` on ARM, 600 s limit, solve unfinished.
The forms below are designs. None is built.** A turn is one value taken
from the work list. The probe prints a turn that feeds 10 million objects
or more. It printed 28.

| Reader kind that leads | Turns | Objects fed | Time | Time for each object |
| --- | ---: | ---: | ---: | ---: |
| `Exported` | 7 | 726 M | 289.3 s | 398 ns |
| `Bind` | 14 | 284 M | 1.0 s | 3.6 ns |
| `Rebind` | 5 | 404 M | 1.3 s | 3.2 ns |
| `Key` | 1 | 11 M | 0.5 s | 50 ns |

The table has 27 rows of 28. **Objects fed is not time.** `Bind` has 57 %
of all objects fed at 486 s, but it copies most of them as set words.
`Exported` has 16 % and at least 68 % of the time: the seven turns, and
41 s between 102 and 144 s when almost no other kind moved. The solve is
in one more turn from 495 s to the limit. It costs the same for each
object, but the probe prints a turn only at its end, so its kind is not
known.

#### `Exported`: requested names times modules times strings

Almost all the work comes from one site. `doctest._normalize_module` calls
`__import__(module, globals(), locals(), ["*"])` with an open name.

1. The row of the open name holds the marker and many strings.
   `ImportName` follows each string. This gives 9,490 requested names.
2. `FromList` sees `"*"` and installs one `Exports` reader for each
   requested name, on the registry cell of that name.
3. An open store to `sys.modules` reaches every registry cell. So each cell
   holds many modules, not only its own.
4. For each requested name and each module, `Exports` installs one
   `Exported` reader on the elements of that module's `__all__`.
5. Unseen code can write `__all__` of a module that it holds. So the
   elements are open too, with 10,927 inputs: 2,343 constants and the
   marker, and 8,584 spellings from formatted strings.

One turn is one module: 9,492 readers times 10,927 inputs is 103.7 million.
Two of the readers are the star imports of `dis` and `tokenize`.

**It is not one constraint that fires again.** The seven turns have seven
different values, three IDs apart. Each is the element row of another
module. The probe's `deliveries_again` misled us. A reader gets the
constants in one delivery and each large group of spellings in another, so
nine deliveries in the same turn count as eight repeats.

**Nothing stores into the namespace of doctest.** The reader has the
`Prepare` use, whose destination is void. The 9,430 new cells of a turn
belong to the module that the turn reads. The read `M.name` makes a cell
for each string. Each new cell then gets about four store edges from the
open stores that already reach every module.

**The product form.** `Exported` does two things. The attribute read needs
the module and the string, not the requested name. The child import needs
the requested name and the string, not the module. So the triple product
is two pair products.

- Install one read for each module and calling frame, without the
  requested name. A turn falls from 103.7 million inputs to 32,781 with
  the three frames here, about 3,164 times fewer.
- Install one child reader for each requested name that is a package. Its
  input is the union of the element rows of the modules in its registry
  cell. The union costs set words. A name that is no package needs no
  reader for a plain string, because `import_child` already returns early.
  A dotted string still records its demand, so that case needs its own
  check.

This form keeps the meaning. It also serves a closed name and a listed
`__all__`. Later work is one read for each new pair, not for each triple.

**The held form.** If unseen code holds module `M`, it has every cell of
`M`, its `__getattr__` and its type. A void read of an unknown name from
`M` then adds no fact beyond the marker. The read needs the marker only,
and a turn makes no cells. This needs proof that the child import and the
native descriptors keep their demand.

**No summary of exports is necessary.** With an open module name the
result is a module of the registry. `unknown_import` already gives the
registry to unseen code and opens the result. The star list has effects
only.

**What an open name lists.** An import whose name the compiler cannot list
links nothing by itself (owner, 2026-12-18). The open part of a name asks
for one thing: any module in the image. A string that the solver follows to
the name is listed. A string that only unseen code can supply is not.

The row keeps that difference already. By reading: unseen code gives a value
the marker only. No edge leaves the set of held values, so a string that
unseen code holds never enters the row of a name. `ImportName` reads the
marker as `unknown_import`, which gives the registry to unseen code and
installs no reader for a name. So each of the 9,490 names came along edges
from code that the solver reads.

An older solver did link the held strings, through a `held_names` set
(`56247c403a`, on `lane/typed-image-admission-2` only). This solver has no
such set. That commit is a donor for the child reader of form 1: it looks
for children only when the name is a package.

Not each of these edges is exact. Three kinds exist because an operand is
unknown:

- `x.name = s` with an unknown `x` stores `s` in that cell of each held
  object (`Derived::Store`).
- A store to the globals of an unknown frame reaches each module
  (`broadcast`).
- A store with an unknown name or key goes to the `rest` cell, which each
  read of the object takes.

The solver sees such a string, but not that it reaches the name. **The row
cannot tell this case from an exact flow.** Nobody has measured how many of
the 9,490 names come only this way. The rule does not say if they are
listed, so that needs a ruling.

Two ways can carry the fact:

- One more bit for each member of each row. It doubles the set words of the
  whole solve, and a member must be delivered again when its bit changes.
- A second row, only for the values that can reach an import name. It has
  the exact edges and leaves out the three kinds. Its cost is the size of
  that backward slice, which nobody has counted. This is the better form.

**The probe arm `6_unseen_strings_unlisted`, not written.** It runs on
functools and on Flask with a limit of 300 s. It has two parts, because the
marker rule alone changes nothing:

- `6a`, a bound: a name with the marker lists no string. If the modules and
  the `Exported` count stay, no provenance can help.
- `6b`: a string is listed only if it is in the second row. It also prints
  the size of the slice and the names that the arm drops.

`6a` must wait until the work list is empty before it asks for a string of
a row without the marker. Otherwise a string that arrives before the marker
is asked for, and the result depends on the work order.

#### `Bind`: one lookup result, many read sites

The row that `Bind` watches is not `self`. It is what a lookup of one name
in one class found. `self` is the `receiver` operand, and for an open
receiver it is the marker already. The row is wide because unseen code can
store any object into a class that it holds.

`Bind` also has a projection already. For an open row it takes only
callables, and it copies bound methods as set words. `Attribute`,
`SetAttribute`, `Format`, `Defaults` and `Super` have none.

The waste is repetition. In the 14 large turns 40,829 deliveries read
4,649 distinct lookup results, 8.8 readers for each. All 40,829 are open.
For the whole solve the file has 48.0 million `Bind` deliveries with a mean
of 64 objects. It does not say how many of those are open. One counter in
the probe would.

**The form.** With the marker as receiver, the result depends on the lookup
result and, for a native descriptor, on the calling frame. It does not
depend on the class or the destination. So one derived value for each
lookup result and frame does the dispatch once, and each site gets a copy
edge. At the rate of the large turns all of `Bind` costs about 11 s of the
486 s. Small deliveries cost more for each object, so this is not a bound.
Price it again after `Exported` falls.

#### `Rebind`: a reader that needs one object

`Rebind` waits for a first default, then ignores all later objects. Yet it
visits the whole row: 490.9 million objects at 486 s, about 1.6 s. The
large turns are replays after merges. The form is a selection that takes
one object and the marker, and nothing after that. The marker must stay,
because it records an unlistable import.

#### What each form touches, and the order

| Order | Form | Files under `flow` | Needs |
| ---: | --- | --- | --- |
| 1 | `Exported` as two pair products | `solve.rs` for the variants, `solve/transfer.rs`, `solve/effects.rs`, a child entry in `solve/imports.rs` | A ruling for `solve.rs` and `imports.rs` |
| 2 | A string that reaches a name only through an unknown operand is not listed | `solve.rs`, `solve/cells.rs`, `solve/unseen.rs`, `solve/transfer.rs` | Arm 6, then a ruling on meaning and for `solve.rs` |
| 3 | A held module reads its marker only | `solve/transfer.rs` | The proof above |
| 4 | `Rebind` takes one object | `solve/transfer.rs`, `solve/values.rs` | None beyond review |
| 5 | `Bind` shared by lookup result | `solve.rs` for the derived key, `solve/transfer.rs` | A new profile and a ruling for `solve.rs` |

The image width comes first. If the image shrinks, doctest can leave the
Flask image and take its cost with it. The defect stays for a program that
imports doctest, so form 1 is due in both cases.

Each form must give the same image on the admission programs in both work
orders. Form 2 can remove modules by design, so it needs its own list.
For form 1 the acceptance number is the `Exported` count of a program that
imports doctest: it must grow with modules plus packages, not with their
product.

### A failed type lookup opens the image (HF-1445, 2026-12-31)

**Status: the mechanism is real, but it does not explain the image width.
Refuted by measurement at `21e38516db` on ARM, 90 s limit.** Closing every
failed lookup does not make functools small.

| functools arm | Modules | Objects held | Openings | State |
| --- | ---: | ---: | ---: | --- |
| product | 419 | 84,670 of 87,240 | 1,282,931 | Sealed in 4.3 s |
| rows | 553 | 121,407 of 129,516 | 6,059,959 | Unfinished |
| 1a, order | 553 | 121,407 of 129,516 | 5,718,409 | Unfinished |
| 1, order and completeness | 553 | 123,466 of 131,609 | 3,571,397 | Unfinished |
| 2, operands only | 424 | 101,354 of 117,969 | 9,979,434 | Unfinished |
| 3, arms 1 and 2 | 444 | 98,731 of 116,260 | 1,731,997 | Unfinished |

An unfinished solve can only grow, so arm 3 is at 444 modules or more. The
line was 305. The rows make the image wider because each of about 230 more
natives has no body, so its result is open and it takes its operands.
In the product 81,581 of the held objects come through an operation on a
value that is open already. So the question is where each open value comes
from, not which operation is first. The text below is the reading that led
to the probe.

`from m import n` and `m.n` reach `attribute()` in `solve/transfer.rs`.
For a module, a function or a bound method it reads the object's cell and
the module's `__getattr__` cell. It then always asks the native type for
the same name, even when the cell exists. A name with no row becomes an
`Unmodelled` open operation. That operation returns an unknown value and
gives the receiver to unseen code, with the cells that it holds. The first
one also exposes the registry, the frame locals and every object
allocated so far. A store, `m.x = v`, has the same miss.

The product gives the solver no attribute row of any type. `Startup::new`
passes only the builtin callables. So `"".join` and `[].append` open too.
`NativeEffects` has one variant, `All`, so each open native gets every
effect.

The recorded openings agree with this reading but do not prove it. For
functools the probe kept its first 32 openings. All are `Unmodelled` and
30 are on `from ... import` lines, such as `from builtins import abs`.
I also counted reads in 96 of the 305 modules of the lower arm. Import
time has 392 imported names and 305 `module.attribute` reads. One of those
697 names is an attribute of `ModuleType`.

Two separate facts would close these lookups.

| Fact | What CPython does | What the solver needs |
| --- | --- | --- |
| Lookup order | An instance entry wins unless the type has a data descriptor of that name. | Ask the type only for data descriptors when the entry exists. |
| Completeness | A builtin type is immutable. A name that no cell, type or `__getattr__` supplies raises `AttributeError`. | A mark that the rows of a type are all its rows. |

The order fact alone is a measurement, not a sound rule. The probe uses
"the module's own code binds the name". In an import cycle that name can
still be unbound at the read. Then CPython asks the type, and the arm does
not. Completeness needs no such guess: the solver asks the type and a
missing row adds no value. It is a constant of the table, so the solve
stays monotone. A partial inventory still cannot prove an attribute
missing.

**The probe.** Each arm runs on hello, functools, re with json, and an
import of a missing module.

| Arm | Change | Use |
| --- | --- | --- |
| product | None | Base |
| rows | Type rows from the oracle | Effect of rows alone |
| 1a | Rows and lookup order | Effect of order alone |
| 1 | Rows, order and completeness | Effect of both facts |
| 2 | Rows, and an open operation gets its operands only, not the registry, frames or heap | Bound only, unsound |
| 3 | Arms 1 and 2 together | Bound only, unsound |

A miss on an unknown constant or on a native object that is not a type
stays open in every arm. **The mechanism is refuted if arm 3 keeps
functools at 305 modules or more.** The base is 419. Arm 3 kept 444. The
earlier arm of 305 modules is no floor, because it kept
the unknown value from every miss.

**Where the rows come from today.** No generated table gives the compiler
type members or completeness.

- `intrinsics/manifest.pyi` lists 2,335 runtime symbols and no type member.
- `public_objects.toml` lists 302 callables and 30 types and no method.
- The `native_method_table!` and `native_method_families!` macros in the
  runtime's `builtins/methods` declare the methods. Other code publishes
  descriptors and exception fields.
- `ClassDeclaration::NativeNamespacePublished` marks a complete class, but
  only at run time.

If the product needs these rows, they have one authority: the runtime's own
type definitions. One source then generates the runtime tables, the
compiler rows and the completeness mark. The oracle's inventory serves the
probe only. Nobody has sized this work, and these numbers do not ask for it
on their own.

## Sources

I read [1, 3, 4, 5, 7, 8, 10, 17, 18, 24 to 30] as source or manual pages, through a tool that summarizes them. For
[2, 6, 9, 11, 12, 13, 14, 15, 16, 19, 20, 21, 22, 23] I read only the abstract, a summary or a search extract.

1. `TypeFlow.java`, <https://github.com/oracle/graal>, `com.oracle.graal.pointsto/flow`
2. RTA and points-to in Native Image, <https://arxiv.org/abs/2308.16566>
3. `context-sensitivity.dl`, <https://github.com/plast-lab/doop-mirror>, `souffle-logic/main`
4. `classdesc.py`, `description.py`, <https://github.com/pypy/pypy>, `rpython/annotator`
5. `dictdef.py`, the same directory
6. Wimmer et al., PLDI 2024, <https://doi.org/10.1145/3656417>; <https://github.com/oracle/graal/issues/2384>
7. <https://www.graalvm.org/latest/reference-manual/native-image/metadata/>
8. `Feature.registerReachabilityHandler`, `org.graalvm.nativeimage.hosted`
9. Smaragdakis et al., APLAS 2015, <https://doi.org/10.1007/978-3-319-26529-2_26>
10. <https://rpython.readthedocs.io/en/latest/rpython.html>
11. PIP, CGO 2026, <https://arxiv.org/abs/2512.07299>
12. SkipFlow, <https://arxiv.org/abs/2501.19150>
13. Smaragdakis and Kastrinis, ECOOP 2018, <https://doi.org/10.4230/LIPIcs.ECOOP.2018.23>
14. Hardekopf and Lin, PLDI 2007, <https://doi.org/10.1145/1250734.1250767>
15. Monat, Ouadjaout and Miné, SAS 2021, <https://zenodo.org/record/5140774>
16. Dr Wenowdis, <https://arxiv.org/abs/2403.02420>
17. pyo3 `marker`, <https://docs.rs/pyo3/latest/pyo3/marker/index.html>
18. <https://bugzilla.mozilla.org/show_bug.cgi?id=829243>
19. `effectinfo.py`, <https://sources.debian.org/src/pypy/7.3.3%2Bdfsg-2/rpython/jit/codewriter/effectinfo.py>
20. <https://www.graalvm.org/truffle/javadoc/com/oracle/truffle/api/CompilerDirectives.TruffleBoundary.html>
21. Koka, <https://arxiv.org/abs/1406.2061>
22. Ma et al., PLDI 2023, <https://arxiv.org/abs/2304.12034>
23. Bravenboer and Smaragdakis, ISSTA 2009, <https://yanniss.github.io/doop-issta09prelim.pdf>
24. GraalVM change log, <https://github.com/oracle/graal/blob/master/substratevm/CHANGELOG.md>; class initialization, <https://www.graalvm.org/latest/reference-manual/native-image/optimizations-and-performance/ClassInitialization/>
25. <https://oss.oracle.com/pipermail/graalvm-dev/2020-April/000049.html>
26. <https://v8.dev/blog/hash-flooding>
27. <https://v8.dev/blog/custom-startup-snapshots>
28. <https://github.com/python/cpython/issues/108716>
29. <https://lwn.net/Articles/707619/>
30. <https://docs.rs/wizer/latest/wizer/struct.Wizer.html>
31. <https://arxiv.org/abs/1707.01007>
32. <https://arxiv.org/abs/2401.11029>
33. <https://www.pl.informatik.uni-mainz.de/files/2021/04/inca-whole-program.pdf>
34. <https://cs.ubc.ca/wiki/core/pub/SPL/BDDBDDB/pldi04.pdf>
35. <https://courses.cs.washington.edu/courses/cse503/10wi/readings/p243-bravenboer.pdf>
36. <https://www.microsoft.com/en-us/research/uploads/prod/2018/03/build-systems-a-la-carte.pdf>
37. <https://docs.wasmtime.dev/api/src/cranelift_codegen/incremental_cache.rs.html>
38. Doeraene and Schlatter, OOPSLA 2016, <https://2016.splashcon.org/details/splash-2016-oopsla/36/Parallel-Incremental-Whole-Program-Optimizations-for-Scala-js>
39. Native Image Layers, <https://github.com/oracle/graal/issues/7626>
40. TPDE, <https://arxiv.org/abs/2505.22610>
