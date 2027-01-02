# The compiler pipeline moves from Python to Rust

The order of work is [the switch](#the-switch-adopted-2026-12-23), adopted 2026-12-23. It replaces the front-half order of
2026-12-12. The integrator accepted the architecture on 2026-11-28. Public main
`4fc623e19fcc` carries the admitted Rust discovery and binding reuse slice (HF-938).
Public main `db23eff1b68d` carries opaque Rust callable
operations through Python module and program assembly. Whole-module Rust lowering (HF-981) and
the Rust CLI driver (HF-982) remain open. This document owns the decision, boundary and order.

## Why

The compiler still starts host Python to admit inputs, consume binding facts,
lower remaining bodies and assemble the build. Rust resolves the program graph
and holds the source revisions that produced its answers. The emitted programs run independently of host Python.

| Evidence (macOS arm64, 2026-11-28) | Python today | Rust reference |
|---|---|---|
| SQLGlot discovery and binding analysis, cold (181 modules) | 686 s wall, 677 s CPU, 2.96 GB peak, 33,225 fixpoints | Pyrefly 1.5.0 checks the same 84,549 lines with full type inference in 0.16-0.25 s wall, ~1.05 s CPU, ~280 MB |
| Same, at one fixpoint per scan unit (best Python design) | about 70 s (5,891 units x 12.4 ms) | about 1 CPU s at Pyrefly's rate |
| No-change rebuild | 0.20-0.29 s, mostly interpreter startup and imports | uv, Ruff and ty answer in about 10 ms |

The owner's target is 1000x for discovery (integrator, 2026-11-29): cold SQLGlot discovery at or
below 0.69 s and an edit's discovery at or below 30 ms, with peak memory near Pyrefly's. No Python
design reaches it; the discovery lane measured the floor above.

## Decision

Under [the switch](#the-switch-adopted-2026-12-23) there is one cut. Item 1
is the earlier plan and is history: move no query group before the switch.
Item 2 describes the boundary that remains until the switch.

1. **Choose the product cut from the work it eliminates.** A typed query owns
   a content-addressed answer such as an import selection, a binding,
   an effect summary or one definition's lowering. Move groups of queries
   and their consumers together when they jointly determine a product
   decision. Resolve cycles in one authoritative component. Design each
   cut around a normal build route that can rely on the new answer and
   remove its obsolete Python producer, transport and cache.
   Bind prerequisite work to that consumer before dispatch. Crate-local
   tests can show representation and semantic parity. The throughput
   milestone needs a product receipt showing which work stops and what
   remains on the critical path. On 2026-11-29 at `608fa893dc`, cold discovery of SQLGlot's 181-module
   graph took 552.937 s under cProfile. Binding took 261.999 s and demand solving took 185.461 s.
   Scan writes, alias publication and key construction together took 40.795 s. Of the 19.950 s
   building keys, 18.046 s was already charged inside writes and alias publication. These three
   groups account for 488.255 s (88.3%) and leave 64.682 s elsewhere in discovery. Cold-build
   qualification also measures lowering, code generation and linking through the public CLI.
2. **One boundary, crossed once per build, priced by what Python still reads.** The Rust compiler
   process (the `molt-backend` binary and daemon) owns the query database. The Python CLI sends
   one request per build naming the entry and target, and receives one content-addressed result
   artifact holding exactly the answers its unported code reads, generated from the one boundary
   schema and read lazily, so Python decodes only what it touches. No per-wave or per-module round
   trips, and no answer crosses back into Rust. This boundary serves only the period before
   [the switch](#the-switch-adopted-2026-12-23), which deletes it with every other crossing in one change.
   No producer moves alone.
3. **Parser: Ruff's `ruff_python_parser` and `ruff_python_ast`** (MIT), the parser Ruff, ty and
   Pyrefly share. They are not on crates.io: pin a git revision with provenance, apply the
   newest-release-at-least-7-days rule, and record the license notice. Parse acceptance must match
   CPython for every target minor (3.12-3.15), proven by a differential against CPython's `ast`
   over the stdlib and the parser test corpus.
4. **Structure: per-module work, then one solve** (Pyrefly's split). Each module's binding table
   is computed from its source alone, with typed premise guards where Molt's flow-sensitive
   analysis reads a cross-module fact; one global solve resolves those facts. Tables are keyed by
   content and import closure, so they are reused across builds, programs and (for the stdlib) the
   toolchain release.

## How Astral engineers the Python and Rust interplay

Astral (uv, Ruff, ty) is the closest prior art for a Python toolchain written in Rust:

- **The Rust binary is the product; Python is a delivery channel.** ty and uv publish per-platform
  wheels tagged `py3-none` that carry the executable, built with maturin's binary mode, so `pip` and
  `uv` install the tool like any package while no Python runs on its hot path. PyO3 extension
  bindings of Ruff exist only as third-party projects.
- **Shared crates, not shared processes.** Ruff and ty share `ruff_python_parser`,
  `ruff_python_ast` and their semantic crates; Pyrefly reuses the same parser.
- **Real Python only as a cached subprocess.** uv learns an interpreter's facts by running a small
  query script once and caching the answer per executable (`uv-python`, `Interpreter::query` and
  `InterpreterInfo::query_cached`); build backends run as subprocesses. Python's answers are data.
- **Incremental by construction.** ty builds on Salsa queries; Pyrefly is module-centric. Both
  answer an unchanged request in milliseconds.
- **Every change is measured.** Astral runs per-pull-request benchmarks (CodSpeed).

Molt follows the same shape: the `molt` command becomes a Rust binary shipped in a `py3-none` wheel
once the driver moves. The current native launcher admits compiled build results before
starting Python and directly supervises admitted native `run` guests on Darwin environment
installations. Cold requests still use `python -P -m molt.cli` (HF-250, HF-982).
After the migration, host Python stays only where its answer is a fact (the pinned CPython stdlib read as data, the CPython oracle
in tests), run as a subprocess with its answer cached and keyed; and each phase's move carries its
own before and after measurement.

### Class facts and incremental compilation in Imre

At Imre revision `c5e6864ecae4`, class capture and annotation reads are
recorded against the class definition. Exact-call analysis queries a Salsa
census of member writes for each file, then checks whether a write can affect
the receiver or the class that defined its method. Molt needs equivalent
dependencies for its own dynamic dispatch and frame rules.
[Class capture](https://github.com/astral-experiments/imre/blob/c5e6864ecae47d18ca3159eaf44efbc90569741b/crates/imre-compiler/src/frontend/function_scope/class_metadata.rs#L14) ·
[Member writes](https://github.com/astral-experiments/imre/blob/c5e6864ecae47d18ca3159eaf44efbc90569741b/crates/imre-compiler/src/analysis/exact_calls.rs#L70)

Imre retains its semantic database in the `IncrementalCompiler` process.
Its file entry point resolves imports and checks the reachable program on
each revision. Its edit tests compare an independently constructed compiler
with the retained one. Molt's equivalent oracle needs to exercise both
provider insertion and withdrawal, used parameter renames, mutations of a
class or callable, and recovery after a rejected revision.
[Incremental compiler](https://github.com/astral-experiments/imre/blob/c5e6864ecae47d18ca3159eaf44efbc90569741b/crates/imre-compiler/src/lib.rs#L1057) ·
[Edit controls](https://github.com/astral-experiments/imre/blob/c5e6864ecae47d18ca3159eaf44efbc90569741b/crates/imre-compiler/src/analysis/incremental_tests.rs#L80)

On public Molt `7d2a890ad6`, a native build of the SQLGlot 30.24.0
TPC-H application took 645.34 s wall on an Apple M5 Max with 128 GiB of
memory running macOS 26.4 arm64. The application cache started empty. The
release compiler executable selected by `--backend llvm` and the dev-fast
runtime were already admitted. The guest build used the dev profile. Discovery
took 258.07 s and IR lowering took 104.64 s. The emission receipt identifies
`native-workers` as the path that produced the object files. The 186.46 s
backend stage includes worker compilation under the requested configuration.
The executable reproduced all
58,114 bytes from independent CPython 3.15.2 execution. A **1,000×
cold-build improvement** requires the entire build invocation to finish in
**0.645 s** under these conditions. Guest execution and edits have separate
measurements below.
Eliminating the measured discovery time alone would yield at most 1.67-fold
with all other measured costs fixed. Each experiment should identify its
effect on source analysis, emitted IR volume, and backend work as well as
the public command's wall time. Imre's checked CLI rejected this SQLGlot
input at the sealed export `builtins.type`; it supplies no equivalent cold
build timing.

### Work that can disappear across compiler stages

The Rust port has three opportunities to change how much work the product
performs. The SQLGlot fixture gives each one a falsifiable test.

1. **Discover dependencies once per semantic change.** Cold discovery
   parsed 181 sources. It recorded 51,167 import-query observations over
   5,899 distinct scopes. Its 1,961 resident owner batches spent 4.09 s in
   measured round trips. The expensive question is which changes require
   another binding or demand computation. A resident Rust query can retain
   the exact dependencies it read, including absent providers and namespace
   writes. A revision that changes their answer must reach the consumers.
   A different revision that preserves the answer should stop there. Check
   the resulting graph against a fresh solve after addition, withdrawal,
   rebinding and reversal. Incremental whole-program lattice analysis
   makes the sensitivity of the result to an edit an empirical question.
   [Szabó et al., PLDI 2021](https://doi.org/10.1145/3453483.3454026)
2. **Keep declarations and their effects distinct.** In the edited
   61,990,440-byte native executable, module initializers and their chunks
   occupy 12,740,104 of 53,716,432 machine-code bytes. Python callable
   bodies occupy another 39,858,952. Bloaty and Mach-O function starts
   independently give these linked text sizes. Represent code identity, parameter
   layout and source positions once. Keep default evaluation, decorator
   calls, class namespace stores and failure order in the executable
   sequence wherever Python can observe them. Count eliminated operations
   at frontend publication, terminal IR and linked text. Validate the
   native and Wasm outputs with a custom class namespace that observes
   stores and a getter or decorator that raises.
3. **Carry semantic identity to the consumer that can use it.** In the
   edited fixture, an ARM64 call in `_traverse_ctes_poll` loads
   `scope.ctes` with the generic attribute cache. The source declares
   `scope: Scope`, and `Scope` is decorated. The annotation identifies
   a candidate class. The live class, attribute hooks and descriptor
   determine the actual lookup. A guarded lookup can reuse the selection
   and still invoke the current getter on each access. Check replacing
   the descriptor or changing a base between generator resumptions, and
   passing an unrelated receiver. This is also a test of which facts
   survive suspension and cross-module publication. Profile-guided
   receiver selection has precedent in SELF.
   [Hölzle and Ungar, PLDI 1994](https://bibliography.selflanguage.org/_static/type-feedback.pdf)

The callable declaration experiment uses the existing compiled code owner for
every source function, method, lambda and stateful poll. Its declaration carries
the callable's name layout and execution kind. The existing frame-location
producer supplies the location table independently. Default evaluation still
produces the positional tuple and keyword dictionary at the source statement.
The shared Rust lowering attaches those per-function values and captures the
active globals. The code slot retains the immutable code object so another
execution of the same declaration can reuse its signature and lexical layout.
Each execution allocates its own function and closure and runs annotations,
decorators and namespace stores at their ordinary source positions.
The source emitter requires a compiled code slot. Python computes the
callable facts and frame locations and publishes the typed initializer in
SimpleIR. Rust lowers the initializer and materializes or attaches its code.
The synthetic native-export wrapper owns its packed metadata emitter.

Class-body code uses the same compiled declaration format. The class statement
publishes a code-owner symbol, its static names and a separate location table.
Shared Rust lowering resolves the symbol to its slot. The runtime materializes
the code on first use with the class scope and lexical qualified name.
Subsequent evaluations use that code and execute the class statement with its
current namespace, globals and builtins.

Across 181 retained SQLGlot module contexts based on `d0438310a630`, all
1,490 class bodies used the compact initializer. Published operations fell
from 1,549,488 to 1,520,523. The reduced initializer sizes removed 12 synthetic
module chunks. Every source code-owner symbol remained present, including
all 6,311 callable declarations. In that run Python visited the class suites and
computed their name tables. Classes inside Rust bodies now use the lexical
layout for both free variables and cells. The remaining Python class
constructor still records empty lists. On CPython 3.15 a
class that reads an enclosing `x` and defines a method referencing `__class__`
can publish `('x',)` in `co_freevars` and `('__class__', '__classdict__')` in
`co_cellvars`. The source lexical owner and class frame must agree on these
names before this part of class introspection can qualify.

The Rust source-body producer reads synchronous callable bodies from the same
canonical tree as resident discovery. It emits complete SimpleIR for admitted
synchronous cell-free functions and their nested declarations. A source
and target keyed receipt carries the lexical reads, frame layout and
operations that capture a read across callbacks. The
build's binding facts select the required captures. Python assembles
declarations in the remaining Python scopes and lowers their closures,
suspended functions and generated helpers.
Each refused body carries its owner, independent refusal sites and the
origin of dependent and unexamined sites. The callable publisher issues these
typed facts with the selected program revision after import settlement. The build
diagnostics list the rows as `source_body_refusals` and count roots by cause and
by cause and node class. Missing direct bodies are compiler errors.

Discovery owns the constructor list in `syntax_node_classes!`. It distinguishes
the async forms of functions, loops and context managers and the two forms of
`try`. The same list produces CPython class names, statement and expression
membership, and the backend conversion to and from the protocol's existing
node kinds. Rust checks coverage in both directions. The differential compares
each class and both family predicates with the target interpreter.

Rust publishes the final operation array when settled binding removes every
optional read capture and the declaration needs only that array's positions.
Python binds the declaration's symbol and publishes its location table, then
carries the encoded array through module caching and the existing
`molt_ir::addressed_program` transport. Sparse facts let assembly inspect the
array's operation kinds and symbol references. Required captures, location
tables shared by multiple activations, and program transforms that rewrite the
body use the editable representation.

Public merge `db23eff1b68d` landed after the managed merged-tree gates. Its
qualification on the `dbe5084255` base matched the 231-byte CPython callback
fixture on native LLVM and linked Pure Wasm. An ordinary textwrap application
matched 108 bytes cold and 111 bytes after a width edit on both targets.
All four textwrap builds carried 38 Rust operation arrays containing 585
operations through final program assembly with zero Python operation-dictionary
decodes. Native cold still emitted 500 bodies in Python.

The separate 181-module SQLGlot source replay published 776 Rust bodies and
14,656 operations without decoding their operation arrays. Every Rust function
record matched the previous source replay byte for byte. Python emitted 6,232
bodies and 1,334,801 operations and made 226,108 visitor calls. Its 181 module
initializers and 516 chunks accounted for 494,915 operations and 45,253,254
of 110,409,047 total retained Python body bytes. The CLI still performs Python
module lowering, assembles the program, and orchestrates backend work.
Matched cold and edit CLI wall time, CPU and peak memory remain open for the
whole-module migration.

Public main `e1f4b1db9b47` consumes source namespace facts to plan the registry before any
lowering worker. A from-import of a fixed provider preserves its path probe
when a package, `__path__` binding, PEP 562 hook, star import or incompletely
analyzed alias can make the probe observable. The Rust declaration response
carries the star-import fact. The registry no longer scans emitted operation
dictionaries to detect path stores. Its native and linked Pure Wasm PEP 562
witness on the `db23eff1b68d` base matched the same 849 CPython bytes on both
targets, including one path callback for an already-bound member. Both builds
still published 91 Python bodies, including all 11 module initializers and
11 chunks. The emitted initializer and chunk operations numbered 6,428
for native and 6,421 for Wasm. Both builds carried 7 Rust callable bodies
and 112 operations without opening the operation arrays in Python.

The Rust module emitter can read the registry's sorted namespace layout and
retain symbolic global slots until placement. An ordered initializer records
the exact import site decisions and global indices it uses, including a
missing slot. A held body can retain its digest after an unrelated provider
addition. A changed import decision or consumed index requires rebuilding the
body. Whole-module qualification must also carry the declaration's code-slot
identity and preserve static cells and proven calls. The ordinary CLI admits
complete literal initializers from the retained Rust source revision. Native
Cranelift and linked Pure Wasm, both targeting Python 3.15, match the 36-byte
CPython mutation fixture. The provider's 81 Rust operations reach the backend
as their original encoded array, with zero Python operation opens and zero
source reparses in both cold builds. Python visits seven other initializers.
A trailing comment edit preserves the provider's semantic body digest and
each target's executable bytes. The unchanged build acquires the provider once
in the Rust producer from persisted syntax facts. Inserting an unsupported
conditional into the same provider restores its Python owner and preserves
guest output. Removing the provider withdraws its body and yields the same
import failure path as CPython.

A control that requires a static-cell rewrite opens the array once and withdraws
the original seed. The source revision and execution inputs are separate from
the neutral function digest. The compiler needs one typed initializer effect
and binding authority for both the continuing legacy producers and the
Rust-owned modules. Final assembly can fill the existing
addressed program with held Rust bodies and place both sets of symbolic
references under the same program ordering.

The initializer receipt carries the import-hook premise from the same
program analysis that selects import dispatch for legacy bodies. Rust lowers
eager import statements in module, class, direct callable and suspended
callable frames using that premise. The lexical binding decides whether the
returned value goes to a local home, class namespace or live globals. A change
to hook admission invalidates the receipt for the prior dispatch. One constant pool per source compilation unit gives observable
import lists the same identity across calls and sibling code objects.

The initializer receipt can carry a proof that frame locals are stable.
With that proof, a parameter reaches type flow through its SSA binding, and
withdrawing the proof changes the receipt even when the source is identical.
The public release LLVM experiment specialized and inlined an imported
integer helper and still handled the arbitrary-precision call.

The build requests writable frames when the program has a potential frame
writer or lacks a namespace premise. A settled absence of writers lets the
issuer use stable local homes. The experiment at
`4e4057d37b` classified general attribute forwarding as a frame-local write.
That expanded the dataclass witness from 15 to 34 modules and lost the
computed SQL dialect provider in all three binding variants. A stable-frame
proof must bind the receiver and selected attribute to a real frame and
account for aliases, callbacks, native code and escaping proxies. Preserve
the computed frame writer witness and the exact cold and retained import
edges when enabling the proof in the Rust-led build.

For a synchronous fast local, distinguish the location of the current
value from the existence of a binding. A PEP 667 proxy can replace the
value of a bound local, so a writable frame still requires a live load.
The proxy cannot delete that binding. Only a potentially unbound home
needs a missing-value test. A source deletion, a skipped assignment or
an exceptional predecessor can still require it. The successful edge of
an assertion sees the bindings after the test. Only the failing edge
evaluates its message. This rule does not change cell or suspended-frame
reads.

In a matched release LLVM probe, the conservative policy at `5123b1a145`
raised the imported integer loop from 36.92 to 225.99 retired instructions
per iteration. Both builds returned the same results, including the
arbitrary-precision control. The conservative artifact retains direct calls
to the helper and a frame-home load in the helper. The count measures
the loop on one ARM64 host.

The discovery transfer for reflective member calls already tracks the
callee identity, receiver origins and selected member. Use those facts to
scope frame-write effects to reachable activations. Specialization and
artifact reuse must depend on the same assumptions. In TIR, use the existing
`HomeBindings` analysis to retain SSA bindings across regions proven free of
frame writers. Evaluate the used homes at their reads and observers.
Invalidate at callbacks, asynchronous polls, native calls,
suspension and finalizer execution when they can replace the binding.
Forward a load only when its incoming binding is initialized and its
representation, owned reference and exceptional behavior are preserved.
Keep homes reconstructible at observers. Verify both the generated hot
path and the real frame mutation across fresh builds, retained edits and
withdrawal before extending the proof to another activation.

In the 181-module receiver replay, 465 offered bodies lacked an admitted
receiver plan. Of these, 240 produced identical operations under temporary
register renaming when the receiver guard alone was varied. Ordinary method
loads accounted for 208 of these bodies and 1,173 Python visits. The same
source shape in `typing.deprecated.__call__` reads a callable field through a
guard and calls the result. Carry the resolved member, receiver and call
binding facts at each use. The current solver in
`molt-passes/src/tir/passes/exact_receiver_fields.rs` reads class stamps,
proven allocations and specialized parameters. Source lowering emits generic
field operations and a method load paired with its captured arguments. That
pair lets the solver specialize the selected method while preserving the
two references held across argument evaluation. A parameter annotation alone
cannot prove a field offset or a method target. Named calls additionally need
the active frame's namespace, builtin identity and code-rebinding facts.
An import origin alone cannot establish the callable value.

On the public base `ef91ddf6808b`, a replay of 181 SQLGlot module contexts
assigned 776 of 7,008 bodies to Rust across 85 modules. Those bodies emitted
14,656 operations and bypassed 2,511 of 228,619 Python visitor calls. The
candidate published 1,349,457 operations against the original 1,349,455.
Its 776 publication calls decoded 13,825 operation dictionaries in Python,
returning 12,981 after capture selection and before frame locations. Both
versions of the edited SQLGlot entry used Python for all 140 visits and
emitted 668 operations. Global name
resolution and loops in that entry remain on the Python path.

The native LLVM and linked Pure Wasm callback witness exercises lexical
assignment, rich comparison, truth conversion and a raised exception. Five
function bodies bypassed 34 Python visits. Both guests preserved operand and
exception identity, callback order, finalization of an overwritten local,
annotated containment with a foreign receiver, and the comparison's traceback
span. The named local transport and origin exception check in
`zipimporter.create_module` give the same function digest as Python. An
ordinary `str` annotation on `difflib.IS_CHARACTER_JUNK` contributes a
Python container hint; Rust emits the dynamic containment operation whose
runtime dispatch observes the actual receiver. A separate textwrap application
moved 38 library bodies and bypassed 101 Python visits on both targets.
Changing width from 20 to 17
relowered the entry in Python. Its output matched CPython at both widths.

On the earlier public base `66ba18df54af`, the ready-tool textwrap cold build
on a shared macOS arm64 machine took
18.13 s on the control and 21.24 s with the source-body producer for native
LLVM. The linked Wasm times were 47.75 s and 22.21 s. The corresponding native
edit times were 4.49 s and 3.97 s, and the linked Wasm edit times were 8.23 s
and 29.11 s. Each coordinate has one observation. These measurements support
an ownership change and leave end-to-end latency open.

`runtime/runtime_abi.toml` owns the declaration format. The ABI generator
emits the typed Python producer and Rust reader from that schema. The
development compiler includes the generated encoder in frontend cache
identity. The declaration bytes contain four little-endian 32-bit words for
first line, positional-only count, positional count and keyword-only count,
followed by one byte each for execution kind and variadic flags.
Length-prefixed WTF-8 strings carry name, qualified name, filename and
optional docstring, then the variable names, code names, free variables and
cell variables in four counted lists. An optional absent string uses the
length `0xffffffff`. The contiguous
parameter prefix of variable names supplies the signature's names. The
operation carries its declared code-slot identity and dynamic values through
frontend publication and native/Wasm lowering.

A replay of the same 181 retained SQLGlot module contexts at public `300d1356c2`
and the experiment preserved all 6,311 declaration sites. Published operations
went from 1,867,915 to 1,549,488. The recurring `Expression_flatten_poll` body
went from 255 to 211 operations and from 19,691 to 16,465 encoded bytes. A
standalone callable-creation fixture matched the CPython 3.15 output on native
and linked Pure Wasm. Its assertions check shared code, separately owned
closures and defaults, and a decorator failure before a custom namespace
receives the method. The order-balanced replay with the generated schema
measured median wall time of 46.25 s and 44.10 s, including record hashing.

On macOS arm64 with the release LLVM host compiler and the development
runtime, both native SQLGlot arms matched independent CPython 3.15 output in
all three build states. The public arm was `300d1356c2` and the generated-schema
arm was `00d2e4c5b9`. Each used its own primed compiler and runtime. The cold
build started with an empty application cache for each arm. The no-op and
edit reused that arm's artifacts. Removing the unused source fallback
subsequently preserved the header and every encoded function body across all
181 retained contexts.

| Build | Public wall, s | Generated-schema wall, s | Public peak tree, GB | Generated-schema peak tree, GB |
| --- | ---: | ---: | ---: | ---: |
| Cold | 457.55 | 455.15 | 4.992 | 4.761 |
| No-op | 16.30 | 14.73 | 1.465 | 1.376 |
| Edit | 51.17 | 43.26 | 3.668 | 3.162 |

Cold IR lowering took 69.51 s and 51.79 s. The linked executable went from
62,007,000 to 57,984,744 bytes. Four order-balanced runs of each edited guest
measured median wall time of 1.039 s and 0.990 s with peak RSS of 108.26 MB
and 111.99 MB. The closure fixture's 100,000-iteration median went from
0.723 s to 0.240 s. Each additional 1,000 creations allocated 1,000 functions
and 1,000 cells in both arms, with code-object allocations going from 1,000 to
zero in the `alloc_object` log. The candidate passed the shared-code assertion
that failed on public. Receipts are under
`source-frontend-20261202/declaration-inventory/compiled-declaration/product`.

An edit also shows where the backend can stop earlier. LLVM workers reused
370 of 372 application objects, yet the backend spent 41.42 s and prepared
a terminal plan covering 4,013 functions. Three functions went to the two
new worker jobs. Identify what changed in the existing plan before
reconstructing all constituents. Code slots, shared ABI, callbacks, import
registry entries and externally reachable functions are part of the proof.
Use a fresh build and an independently executed guest to check the result.
Report cold compilation, edit latency, startup, repeated guest execution,
peak memory and deployed bytes separately for native and linked Wasm.

### Sharing the parsed module with ty

For each admitted file and target Python version, the resident Rust frontend can hold
one `ruff_db::parsed::ParsedModuleRef` while ty builds its semantic index and Molt
lowers the same borrowed `ModModule`. The reference keeps the AST live through both
reads. Molt still checks Ruff's parse errors, target-version syntax and its own
CPython admission rules. The source text passed to lowering must come from the same
database revision. [Upstream parsed module ownership](https://github.com/astral-sh/ruff/blob/481071f9f57999c484d5920b5d6ca8f97b132f20/crates/ruff_db/src/parsed.rs)

A December 1 Rust differential linked Molt discovery at `c36b1488fb6` against the
Ruff revision used by ty 1.0.0, `481071f9f579`, with Molt's existing Unicode-name
repair. The resolver matched 192 SQLGlot queries covering 184 distinct files.
For Python 3.12, the shared and standalone parse paths produced identical canonical
nodes and source positions across all 291,699 nodes. On a separate three-revision
import edit, ty's binding query accepted the retained AST node, the withdrawn
name disappeared, and Molt lowered that same AST on each revision. This qualifies
the borrowed-AST interface. Whole-build latency and peak memory remain open.

Keep the annotation's declaration, the value Python binds at the call, and the
optimizer's exact class and range facts distinct. For example, `*args: int`
annotates supplied elements, while the bound local is a tuple. An `int` declaration
admits an overriding subclass. Rust's existing exact-parameter contexts and
representation solver can consume stronger caller evidence. Runtime import order
also matters. In a circular import, ty 1.0 inferred `Literal[42]` for a name that
CPython and the Molt native executable both observed as the earlier string.
Molt's executable import and publication analysis owns that distinction.

## Python-to-Rust transpilers

- **Depyler** (paiml): annotated Python to Rust through HIR and type inference. Its README lists
  broad feature support, but its own validation reports gaps in generators, exceptions and
  iterators, and 80% of its internal examples passing in 4.1.1. Molt's compiler relies on exactly
  those features, and translated code would keep the dynamic structure the move is meant to remove.
- **py2many and older projects** target a typed subset and share the same limits.
- **mypyc, Cython, Nuitka, Codon, LPython** compile Python to C or native code. mypyc could speed
  the current CLI by a constant factor, but it keeps CPython on the build path and adds a second
  build of the same code: debt for a bridge the Rust move replaces.

None of them produces the typed, per-module, incremental design the targets need.

## Alternatives rejected

- **PyO3 extension modules.** A second boundary beside the daemon protocol; an extension module to
  build, package and admit into every CLI environment and target; the GIL around calls; FFI
  marshalling of Python AST objects; and Python stays the driver forever. Acceptable only for a phase
  that must be called at fine grain from Python, and none is planned.
- **Depyler or other Python-to-Rust transpilers.** Translated code keeps Python's dynamic data
  (string-keyed dicts, untyped values), which contradicts the typed-identity rules, and leaves
  unidiomatic Rust to review and maintain. The point of the move is a better design, not the same
  design in another language.
- **Self-hosting: compile the Python compiler with Molt.** Attractive later, but today the compiler
  uses Python outside the verified subset and Molt's generated code does not yet meet the C bar.
  Revisit when it does.
- **Optimizing the Python implementation.** Refused. The Python front end is frozen donor text,
  and its discovery gets no more work. The measured floor was about 70 s.

## Open alternative: coarse stages with summaries

Recorded 2026-12-13. Not decided. Measurement decides it, not reading.

matklad, "Against Query Based Compilers" (2026-02), argues that the dependency structure of
the language sets the cost of an incremental build, and that a fine-grained query database
pays bookkeeping on every edge. The alternative is three coarse stages:

1. Parse, resolve and lower each file in parallel. Emit one signature summary per file.
2. Resolve signatures across files. Run this again only when a summary changes.
3. Compile function bodies in parallel against the summaries.

This design names a query database as the owner of dependency tracking (see "Query
dependencies and persisted answers"). The closed-world stdlib plan already requires a
content-addressed summary per module. So the two shapes share the summary and differ in
what sits below it: queries per fact, or one stage per file.

The test: on the named product cells, compare an edit that keeps a module's summary with an
edit that changes it. Record wall time, queries or stages run again, and peak memory. The
owner of the front-half integration row records which shape its code builds today.

## Python producer burndown

### Daily compiler and driver inventory (2026-12-14)

The corpus driver runs independent discovery operations in one source session. Unioning entry roots would leak writers between programs. A retained imported body requires equality of source and initializer context within one target and phase, and publication must pass the source fence.
Compare [hybrid incrementality](https://arxiv.org/abs/2002.06183), [Bazel workers](https://bazel.build/remote/persistent) (Apache-2.0) and [rustdoc](https://github.com/rust-lang/rust/blob/main/src/librustdoc/lib.rs) (MIT/Apache-2.0). No persistent result cache. Count direct live allocations separately from allocator churn and nested payloads.

Baseline `41d9dfe873` has 197,063 authored Python lines in this boundary.
[The switch](#the-switch-adopted-2026-12-23) replaced the route-by-route cutover dated
December 20. The order column below records that older plan. Read it as the
remaining dependency of each stage, never as the order of work. Completion
requires every production row to have zero Python producers and no Python
invocation from the driver.
The two native diagnostic cells do not cover packaging, extensions, JIT or
Wasm. A percentage measures a timer interval, including nested Rust calls,
never the share attributable to a language.

| Stage | Python lines | Rust lines | SQLGlot cold / ready % | Hello cold / ready % | Order and remaining dependency |
|---|---:|---:|---:|---:|---|
| Command and entry | 20,517 | 7,521 | 0.73 / 1.08 | 26.06 / 40.53 | 4. Rust ready launcher delegates misses to Python build resolution |
| Discovery and graph | 10,980 | 49,235 | 42.71 / 94.81 | 4.58 / 17.14 | 1. Reuse the admitted declarations, retire the diagnostic callback and Python graph projections |
| Module analysis | 27,713 | 192 | 0.04 / 0.02 | 0.05 / 0.14 | 2. Transfer namespace and closure readers with remaining Python body owners |
| Lowering and integration | 46,947 | 11,611 | 8.20 / 2.54 | 16.38 / 8.22 | 2. The cold build missed all 109 Python worker lowering-cache requests. Move complete modules into addressed bodies |
| Backend preparation | 7,111 | 3,447 | 1.10 / 0.95 | 5.88 / 20.32 | 3. Registry, code slots and cell proofs live in the driver |
| Cache and dispatch | 9,902 | 13,597 | 0.20 / <0.01 | 0.40 / <0.01 | 4. The driver still transports and identifies compiled artifacts |
| Held compilation | 0 | 186,848 | 46.37 / 0 | 38.88 / 0 | 3. Rust needs sealed bodies before global assembly for independent codegen |
| Runtime toolchain | 26,227 | 0 | 0.03 / 0.07 | 0.82 / 2.68 | 5. Python selects SDK inputs and invokes Cargo |
| Link and seal | 11,926 | 204 | 0.18 / 0.12 | 1.88 / 0.75 | 5. Python selects link members and publishes results |
| Other commands and targets | 35,740 | — | unisolated | unisolated | 6. Each command must request its own inputs |

Run `27be9bd2` at `41d9dfe873` on molt-linux aarch64 measured native
LLVM dev, full stdlib, 3.15, fs.read after a separate toolchain preheat.
Divide the phase intervals by external wall. SQLGlot (181 modules) took
588.940 / 248.264 seconds and hello (26) took 23.023 / 5.224 seconds.
The unassigned shares were 0.45 / 0.40% and 5.09 / 10.22% respectively.
Both pairs matched the CPython oracle. The diagnostic ready build enters
the compiler and differs from an ordinary launcher hit. SQLGlot discovery
alone took 251.507 / 235.382 seconds, with zero assessment rounds and
0 / 109 Python worker cache hits out of 109 requests. These numbers are
history. The solver replaces this discovery at the switch, and the old
discovery gets no new measurement.

The Rust corpus entry takes one filesystem policy and ordered entry selectors
on stdin with `--corpus`. It emits one JSON line per program, distinguishing
partial and refused closures from failed checks and verified closures.
For each required stage, `not_examined` counts module occurrences that never
entered it. Zero counts are omitted. A null map means no plan was available.
Refused source leaves count as entering nothing. Stage counts use one occurrence
per module per selector. Refusal groups count distinct module revisions across
published selectors, including both provider and lowering refusals.
Programs examined at a stage have entered it for every module occurrence.
Unpublished programs remain in the selector total and have their own count,
but contribute neither examined work nor refusal groups. A published selector
without a plan counts as unknown. Source site counts remain independent. Reuse
credits only the stages entered by that exact fragment. Only a
complete closure with no diagnostics and no missing stage through fragment
verification has the outcome `verified`. That is not a judgment. The image
route reports the last stage that a program entered, and the reference run
counts binding, sealing, publication, judgment and equal output from it.
The frontend stop is after
the first lift. Optimization also runs each admitted fragment through the
module pipeline. Neither constitutes a linked differential result. Compiler
errors fail the run even when later programs finish. In `0e239b77` on
molt-linux, TirOp occupied 216 bytes. The initial fragment lift missed callee
resolution and measured only 18/181 and 2/26 modules. Exclude these samples
from allocation and layout decisions. Count the live operand and result
buffers, boxes and their nested storage, excluding shared interners and churn.

The cache denominator excludes timings tagged `rust_module_initializer`
(`build_diagnostics.py::_frontend_lowering_cache_stats`). At the inventory
base, `publish_module_initializers` also filtered declarations by shape.
Since `db255dc740` the publication result decides ownership for eligible
sources. The driver still requires registry and body-source rows and
excludes support views and native owners. Both script and named entries
consume discovery's spawn support role. It selects a guard on publishing
the main alias, independent of the script's absent spec and package.
HF-1186 tracks the precision of that support role.
The corpus entry attempts planned modules directly. Compare ownership by
module and admitted inputs before attributing a cache miss to a refusal.

#### Assignment expressions (PEP 572)

Evaluate the right operand once and keep its value alive across the store.
Write the target through the same place as a statement assignment before
the next operand runs. Yield the captured object even if releasing the old
binding runs a finalizer that changes the target. Never reload the target.

The symbol table records the destination at binding time. A lambda starts a function scope. A
comprehension passes the write to its nearest enclosing non-comprehension
scope, respecting global and nonlocal declarations. Iteration variables
stay private. Reject rebinding one, assignment in an iterable, and escape
to a class namespace from a comprehension during scope validation. A
direct class-body assignment follows its declared storage. Record each
crossed comprehension's destination and each nested write to module
storage together. The scope graph consumes those destinations. Missing
required owners refuse lowering. Namespace stability consumes the nested
writes even when a callable or generator runs after initialization.

At the initializer, use generated operation effects and receiver provenance
to count both module attribute stores and item writes on the frame globals.
A store to a separate dictionary cannot invalidate a module binding. An
unknown key opens the namespace. A single store in the initializer cannot
prove stability in the presence of a nested writer.

Reuse the entered frame and ordinary capture and store operations from
`6d2e70ab0b`. Avoid the Python visitor's separate alias emission, scan for
comprehension cells and special routing for module writes. Compare object
identity, effect order and binding visibility with pinned CPython, including
a generator suspended between writes.

A single store site can run repeatedly. The initializer publishes a
once-only binding only if its store dominates normal returns and lies
outside executable cycles. Preserve deletes and unknown writes through
the same publication (HF-981, landed in `b92fb66daa` from donor `279bb63501`). Without that proof,
on Linux ARM the first read after a module-level loop condition assigned
a value returned the pending sentinel. Across four CPython 3.15.2
differentials the entered-frame change alone passed three. Adding the
initializer proof passed all four, including the original module loop.

The storage differential uses CPython's public compile and disassembly
interfaces for executable operands. For the per-block and binder comparison
it reads `Symbol._Symbol__scope` from the pinned symtable implementation. This is a private
field. It distinguishes the actual scope bits when a function named
`top` would otherwise be treated as a module by Symbol.is_global().
The frame layout gives each lexical binding a typed home. A comprehension
borrows its enclosing frame's slot without becoming the enclosing variable.
Compare ordered locals, cells and free variables against each physical code
object. In CPython 3.15.2, `codegen_push_inlined_comprehension_locals`
reserves save slots before the first iteration. A name already used as a
global can still need a local slot. A nested function capturing that slot
does not acquire it as a local. Likewise, `codegen_unwind_fblock_stack`
can emit a cleanup on an early transfer before the next local is assigned.
Record the first use in emission order, including that cleanup.

A task publishes a cell once. Its saved local must stay a cell even while
a captured target shadows a free variable. Replace the activation's free
cell tuple at that point so the resumed body and frame observers read the
same cells. The defining function keeps its original closure. Restore the
saved local on normal and exceptional exit.

The opcode comparison checks selection. To check emission, follow the
prepared class mapping probe through the missing branch to the cell or
global load and the join. A type parameter used in bases or keywords
carries its cell from its own evaluator even inside another class.
Execution also requires the provider graph to initialize successfully.

#### Refusal census

The admitted source tree and target drive one lowering traversal. The
discovery grammar names the rejected syntax. Exhaustive Rust matches
distinguish syntax from binding, layout and execution failures. Recover
at statement and expression boundaries. A refused operand records its originating node.
Visit remaining expressions in the enclosing lexical region once. A
declaration can fail before opening its own frame. Report an unopened region once as `NOT_EXAMINED`, with its owner, span
and count of unvisited statements and expressions. Restore lexical homes,
inline targets, control regions and exception destinations on a failed
scope exit before examining siblings. Discard speculative operations
before publication.

Each independent error is a `ROOT`, including an operation that detects
its own failure after one of its operands refused. Only on refusal, follow
the admitted program's SSA definitions to entered reads. One reverse
graph belongs to the admitted source revision across initializer and
callable queries. Every binding edge participates, including intermediate
nodes the emitter never visits. The visit bit controls reporting. Writes replace
old bindings, phi inputs join paths and definition captures feed nested
entries. Report those uses and consuming parents as `DERIVED` with a
direct link to the root. Count a root once per source site and cause across enclosing
owners. Only roots contribute to coverage or live cause counters. The callable and module wires project the same origins.
Both ordinary compilation and
`--corpus` use that rule. The latter writes a summary to stderr after
the per-program JSON lines. Each group counts distinct source sites,
module revisions (module name and source digest) and selectors. The
greedy order covers the most previously uncovered selectors with a root
of that kind, breaking ties by first occurrence. It measures reach.
A selector can need several fixes before it compiles. Report unavailable
inputs, admission errors and compiler failures separately.

Compare matched selectors, target, filesystem policy and compiler profile.
Check accepted closures independently of refused ones. The lowering
timer excludes discovery and serialization. A dropped independent sibling,
a second root for a dependent read, a leaked operand, or admission of a
previously refused body invalidates the measurement.

The source-lowering refusal type does not yet cover the whole compiler.
First unify `ParseRefusal` with `ProgramSourceRefusal` at source admission,
preserving spans for invalid trees. Next join `RefusalKind` and `Decline`
at the decision that owns each unsupported fact. Finally carry typed
backend causes through `CodegenRefusal` in place of strings. Keep those
outcomes separate from lowering coverage until their producers and
readers share the typed projection.

#### Corpus measurements

Keep the optimization and frontend stops separate. Source activation depends
on its literal argument lattice. Separating contextual arguments from the
initial state reduced SQLGlot initializer evaluations from 5,112 to 366
(4,810 to 64 contextual) in run `2732e41b`. The remaining 39 reproduced
panics came from generator fusion in one shared function.

At `ed332abf18` on molt-linux, run `bc0e2ab2` reduced optimizer panics
from 49 to zero. One compiler process per corpus, one release artifact,
no link or product cache. The first 2,750 differential answers through
optimization took 1,469.468 s and all 3,547 took 1,802.342 s (0.51 s/program). The 65
benchmark answers took 20.518 s and matched `ce77ab92` outside timers
and selectors. The benchmark baseline was 17.010 s. These are single
observations, without a speedup claim for the benchmark corpus.

| Corpus | Partial | Source refusals | Verified / planned occurrences (before refused leaves counted) | Imported bodies reused | Discovery s | Optimization s |
|---|---:|---:|---:|---:|---:|---:|
| Differential | 3,544 | 3 | 27,571 / 153,750 | 22,390 | 1,545.720 | 194.517 |
| Benchmark | 65 | 0 | 329 / 1,901 | 218 | 17.061 | 2.727 |

All three source refusals concern unreachable patterns following a name
capture. Of the differential module refusals, 113,944 are import decisions,
6,781 statement lowering, 5,453 declaration layout and one expression.
Of those import refusals, 113,939 came from synthetic member imports.
At `c44be71f2b` a single generated row supplies the binding identity and
callable symbol in every scope. Store it under the actual binding so
replacement and deletion remain visible. Ordinary module imports still
have a discovery edge and must use the import transaction, including the
active hook, even when bootstrap already registered the provider. Compare
[LLVM TargetLibraryInfo](https://llvm.org/doxygen/classllvm_1_1TargetLibraryInfo.html)
(Apache-2.0 with LLVM exceptions). Duplicating the identity map in lowering
would let the two authorities drift. Literal resolver validation, linked
differential results and whole-program declines remain open.

For differential and judge clients, take the target and filesystem fields of
the production revision. Set `filesystem.selectors` to ordered file or module
entries and send one request per shared policy.

```sh
jq '{target_minor,target_sys_platform,filesystem,through:"frontend"}' revision.json |
  molt-backend --corpus > rows.jsonl
jq -c '{index,selector,outcome,reached,not_examined,diagnostics,declines,timings}' rows.jsonl
```

Use `through: "optimization"` to obtain pass declines. The current route ends at
fragment verification, so even a clean closure reports partial. Compare
stage work on those rows. Result comparison requires a judged image and
a separate execution record.
The provider interval includes demand solves. Propagation, initializer
evaluation and local scans can be nested in those solves. Count an observed
transfer once per demand fixpoint, even if it is visited on each round.
Only equal reads justify cross-program sharing. Never union two programs'
writers or roots. Compare [semi-naive evaluation](https://arxiv.org/abs/2105.14435)
and [rustc query validation](https://rustc-dev-guide.rust-lang.org/queries/incremental-compilation.html)
(MIT/Apache-2.0).

#### Native image measurements (HF-981, 2026-12-27)

Compare the combined changes with `2bbfefff9e` on macOS arm64 using
`release-fast` builds of `molt-backend --image`. Both read the same
3.15.2 library and runtime callable inventory. Each process gets a fresh
destination. Within each pair the helper starts with a fresh cache,
runs unchanged and then changes a sibling's value from 42 to 47. A
defining-scope closure then runs twice with that cache. Equal requests
reported a cached object from a store that ended on 2026-12-30. Fresh compilations must identify the running
compiler process. Compare object bytes and all other answer fields except
timing and memory. The edit must change the object.

The scanner, binding inventories, namespace summaries, value solver and module
initializer now ask `CompilerImport::of` for the same generated binding.
An eager, absolute member import can supply a runtime callable or an
inert value directly. Activation writes the original destination. A
registry import, including an actual import of the enclosing module,
retains the ordinary lookup, parent-package and hook obligations.

Keep acquiring a callable separate from invoking it. A callable can be
discarded, passed on, invoked or escape to unseen code. Only activation
creates the value. A call or escape demands the callable's runtime roots.
The generated acquisition identities cover both source and native
functions. The optional contract can also return `None` after a name
arrives. This distinction is observable when fetching a provider would fail.

The native helper build that imports the running module and a sibling
reached six modules instead of seven. It emitted 102 functions instead
of 113, 13,997 operations instead of 16,596 and 100 code slots instead
of 111. The arm64 object shrank from 1,602,720 to 1,344,792 bytes.
This comparison uses the native image request with a pinned runtime
symbol inventory. It covers neither installer startup nor Wasm.

Eight linked cases per build agreed with CPython 3.15.2, including both
helper results, a computed literal import, a closure, an inline cell,
a class-private name, sum and Fibonacci. The command above measures
through object publication. Linking and execution were separate checks.
An earlier comparison during concurrent builds gave cold medians of
957 and 1,028 ms, unchanged 84 and 74 ms, edited 363 and 243 ms over
nine pairs. A repeat balanced which build ran first across 16 pairs.
Cold wall time went from 722 to 575 ms, unchanged from 71 to 65 ms and
edited from 223 to 188 ms. The corresponding median child CPU times
were 1,069 to 866 ms, 69 to 63 ms and 309 to 257 ms. The closure went
from 303 to 262 ms and its repeat from 75 to 69 ms of wall time. The
shared host precludes a release speed claim.

After integrating direct assembly, a fresh comparison of `f858b106b5`
with `3b719a199b` used 16 balanced pairs after warmup. This pair predates
the final refinement of [forwarded arguments](discovery_value_flow.md#call-operands-and-provider-demand-hf-981-2026-12-27). The table gives medians in ms. All
eight objects in each build matched their respective versions before the
merge byte for byte. The four refusal probes also reproduced their
respective answers, excluding timing and memory.

| Native request | Wall before | Wall after | Child CPU before | Child CPU after |
| --- | ---: | ---: | ---: | ---: |
| Cold helper | 622.80 | 495.25 | 944.96 | 768.37 |
| Same source, reused object | 54.61 | 50.45 | 52.64 | 48.64 |
| Edited helper | 191.16 | 155.06 | 275.45 | 227.54 |
| Closure after helper | 262.96 | 222.45 | 400.42 | 348.72 |
| Repeated closure | 56.99 | 52.66 | 55.05 | 50.80 |

The two larger probes still refused publication. `import functools` reached
419 modules and the SQLGlot 30.24.0 pipeline reached 503. Their required
diagnostics fell from 649 to 648 and 676 to 675. The one removed export
diagnostic in both was at CPython's `doctest.py:228`. Passing a dictionary
to `DocFileTest` had supplied the key spelling `package` as a possible
module name. Restoring the aggregate input reproduced the diagnostic.
The unresolved target at the same call remains. The regression
`only_the_bound_keyword_value_can_name_the_import` requires the actual
module and rejects both the key and an unrelated value in both work orders.
Absent-name counts changed from 1,331 to 1,326 and 1,427 to 1,390.
These are resolver candidates, separate from the required diagnostics.
At matching cause, module and source span, the full traces added no sites.
Besides the export change, they removed one open and one native observation
per direct provider import at 46 and 47 sites respectively.

Against `2bbfefff9e`, seven shuffled pairs per probe after warmup gave
the following medians.
The backend reports the highest stage peak in KiB. These times end at
refusal. The installed CLI, linked Wasm and flagship execution goals remain
open.

| Probe | Wall time before and after | Peak KiB before and after |
| --- | ---: | ---: |
| `import functools` | 1,556 and 1,398 ms | 749,104 and 640,448 |
| SQLGlot pipeline | 2,873 and 2,385 ms | 1,175,840 and 976,368 |

#### Rust initializer ownership and image admission (HF-981, HF-1487, 2026-12-27)

The Python driver can issue every module initializer to Rust while the
standalone Rust compiler still refuses the same source. Measure both.

* In the CLI test with the real frontend and a stand-in backend, the two
  entry points shared five initializer digests. The hash-seed program had
  seven Rust owners. In the `ChainMap` program the cold and warm builds
  each had 388 Rust initializers and zero initializer source reparses.
  No Python lowering cache observation exists for these inputs. Equal
  digests establish identity. They do not show that lowering was skipped.
* Start with the admitted `binary_image_closure.compile_modules` list.
  Account for each module exactly once in the worker records. Subtract
  the expected Python hits and misses to get the required Rust owners.
  A missing transitive module can leave every frontend report consistent.
  Even a matching total can hide an incorrect module count. Read the
  original function records after assembly, including pruned bodies.
  Match each Rust owner's initializer digest, body count and operation
  count using only the headers and typed facts. Count all published
  source functions separately. Python workers can contribute Rust
  callables even on cache hits. A Python miss can add lowering work, so
  initializer rows give a lower bound on Rust work in that case. With
  no misses the lowering totals must agree exactly.
* Check the final CLI cache result and the number of one-shot backend
  invocations. A new entry must miss and dispatch once. An exact repeat
  must hit and dispatch zero times, even under a different output name.
  The mixed cases exercise Python cache hits with non-annotation future
  imports. Compare the binary lease and streamed JSON byte for byte,
  along with the payload digest and both cache keys. The large case has
  12,888 functions and writes
  2.40 GB of JSON and 1.75 GB of binary data per build. Compare one
  representation at a time. The smaller cases retain all four byte
  comparisons across hash seeds and worker counts.
* With `molt-backend --image`, both `f858b106b5` and `413eae763e` produced
  linked native programs for hello, the shared import and the hash-seed
  source. Their stdout matched CPython 3.15.2 (`hello`, `42`, `18`).
  The latter compiler admitted five, six and seven modules respectively.
  This exercises direct native compilation. The installed driver and
  linked Wasm still need separate qualification.

On `413eae763e` the 419-module `ChainMap` image stopped at the same 648
import refusals as `import functools`. All 648 also occur in the 503-module
SQLGlot image, matching by cause, module and source span with multiplicity.
SQLGlot adds 21 export and six target refusals.

| Shared cause | Operations | Distinct source spans |
| --- | ---: | ---: |
| Relative package anchor | 553 | 405 |
| Export | 57 | 57 |
| Target | 38 | 38 |

The first question at those 405 statements in 104 modules is which writes
can change the package that resolves the import. A known child alone
cannot answer it. In the [package write fixture](../../tests/harness/corpus/fixtures/discovery/package_store_pkg/first/entry.py),
line 3 imports the same spelling throughout. With line 1 removed, present
and removed again, CPython 3.15.2 printed `first`, `second`, `first`.
The Rust image visited 9, 11 and 9 modules. It refused the anchor at
line 3 each time and emitted no object.

A smaller [solver test](../../runtime/molt-discovery/src/flow/solve/image.rs)
uses an empty builtins module with only `globals` supplied. Both work
orders request `first.leaf` in both versions. Only the version with the
write reports a named `__package__` store at line 1 and requests
`second.leaf`. The namespace remains open even without a store through
an unknown key. Both versions report an unresolved anchor at the import
on line 3. Compare names and source locations across edits because adding
the store renumbers the import operation. A fresh solve after removing
the write restored the original loaded modules and diagnostics.
Incremental invalidation and linked execution remain unproved.

One route to an unknown writer starts with an attribute request on the
package. The loader has supplied a package name and the child can already
be known. A missing member in a partial inventory still leaves native
dispatch possible. Its unknown effects can expose the module registry,
opening the cell that holds the package name. Distinguish a proven
absence along the entire lookup chain from an unexamined member. Check
other routes to the registry independently. A positive child or one
complete descriptor table cannot rule out another writer.

Derive [writer and premise facts in the solver](discovery_value_flow.md#the-four-kinds-are-not-all-reads)
from loader initialization through reachable stores and native effects.
Resolve cycles together. A consumer records the facts it actually used.
If an edit leaves an answer unchanged, stop at that consumer. If it changes
an import, revisit the affected bindings, bodies, objects and link inputs.
Keep the source span and cause for an unknown writer. Never publish an
object on that path. Check both work orders against a fresh solve and
compare the linked output with CPython after each edit.

Judge a representation by the work it removes across the whole build.
A no-change hit should return the verified product before opening the
graph. A leaf edit should read only the dependency columns it needs.
On a cold build include the cost of constructing those columns, retained
memory, bytes crossing process boundaries, link time and guest performance.
Count full IR materializations separately from the test's byte comparisons.
Recount refusals on all three images and name the last completed stage.
The table counts import operations before judgment. Later stages can still
expose additional root refusals.

#### Corpus work and completeness

On molt-linux `c44be71f2b` (`bedb594e`) verified 65,540 of 153,750 module
occurrences in 1,625.197 s. Two plain module imports still refused. At
`3f57f21f0d` (`dbadad6d`) both cleared the import step. One then reached a
module statement refusal. The latter run verified 65,541 module occurrences
and had 77,329 statement, 10,879 declaration layout, one expression and
zero import refusals. Both returned 3,544 partial closures and three
rejected sources. **0/3,547 fully compiled and compared with CPython.**
Cold SQLGlot verified 108/181 (37 statement and 36 declaration layout
refusals). Hello after SQLGlot verified 10/26 (15 and one respectively).
No product cache, optimization, link or guest execution in these runs.

| Frontend work at `3f57f21f0d` | Differential seconds | Work | Cold SQLGlot seconds | Work |
|---|---:|---|---:|---|
| Read | 0.507 | 12,514 captures | 0.006 | 185 |
| Parse, lexical table and syntax checks | 4.545 | 12,514 parses | 0.069 | 185 |
| Bind declarations and canonical program | 2.053 | 12,514 admissions | 0.039 | 185 |
| Provider settlement | 1,329.524 | 1,790,227 requests / 538,041 selected names (3.33×) | 76.366 | 6,093 / 1,254 (4.86×) |
| Demand | 1,314.124 | 26,985 solves / 33,691 catalog visits | 76.291 | 14 / 16 |
| Propagation | 644.380 | 148,594,954 visits / 24,764,835 transfers (6.00×) | 40.659 | 845,081 / 106,586 (7.93×) |
| Local initializer scans | 678.561 | 236,090 | 1.038 | 407 |
| Owner initializer solves | 61.055 | 30,340 (1,814 contextual) | 0.919 | 366 (64 contextual) |
| Lower | 47.903 | 96,806 attempts, 56,944 imports reused | 0.142 | 181 attempts |
| Resolve symbols and lift | 73.910 | 225,135 functions | 1.320 | 3,281 |
| Verify | 8.486 | 225,135 functions | 0.140 | 3,281 |
| Serialize | 0.090 | 3,547 rows | ≤0.0003 | Includes hello |
| Wall through newline | 2,038.708 | 574.77 ms/program | 80.149 | First row |
| TirOp | 216 bytes | 54,944 ops/program including shared references | 216 bytes | 524,954 ops |

These are overlapping intervals. Provider settlement includes demand, which
includes propagation and can run local scans. Local scans also run before
settlement. The provider request count includes queries outside the timer.
Count names per ordered search context and transfers per demand fixpoint.
A different writer or activation can require another solve for the same
module. The counters do not establish distinct cross-program contexts for
all stages. Wall changed considerably between runs even with similar work.

With equal propagation cost per visit and other intervals fixed, one visit
per transfer would give 423.38 ms/program and 44.62 s for SQLGlot. Even
free propagation leaves 393.10 ms/program and 39.49 s. This budget tests
only that repeat. Comparing Linux fragment time with the 645 ms whole
product target identifies the scale of remaining work, without qualifying
the 1,000× cell on another machine or at an earlier compilation boundary.

Run `d6043c34` at `0a6b7a0a7b` changes the unit of propagation. An
initializer or demanded activation enters the frontier once per solve.
Unresolved aliases wait for their provider, and only ordinary activations
grow the literal domain. An initializer transfer stays with its live source
generation under its observed policy, including callback writes. Anonymous
evaluations, reachability, writer sets and output publication stay local to
each operation. Earlier verified-import reuse covered only successful
lowering in the immediately retained closure, after all these solves.

| Same Linux inputs after the change | Differential | SQLGlot |
|---|---:|---:|
| Wall through newline | 1,149.470 s (324.07 ms/program) | 99.681 s |
| Difference from conditional budget | 99.31 ms/program below | 55.06 s above |
| Transfer visits / distinct | 24,764,835 / 24,764,835 | 106,586 / 106,586 |
| Propagation | 514.900 s | 47.111 s |
| Local initializer scans | 21,679 in 25.123 s | 369 in 1.065 s |
| Owner initializer solves | 27,981 in 44.964 s | 366 in 1.142 s |
| Provider settlement | 819.604 s | 95.147 s |
| Demand solves | 26,985 in 805.549 s | 14 in 95.047 s |
| Read / parse / bind | 0.371 / 3.872 / 1.802 s | 0.006 / 0.080 / 0.044 s |
| Lower / lift / verify | 40.931 / 63.650 / 7.211 s | 0.169 / 1.586 / 0.180 s |
| Serialize | 0.088 s | ≤0.0003 s including hello |

The first 2,750 rows took 954.260 s. All 3,547 rows plus SQLGlot and hello
matched outside timings and checkout paths, including footprints and
diagnostic positions. No full program matched CPython. The SQLGlot
regression falsifies the equal-cost projection. Visiting an already seen
transfer was cheap relative to rebuilding flow across widening catalogs.
All 14 solves remain, including those after namespace writer changes.
A solution must distinguish new reads from withdrawals and check the
contexts it carries across catalogs. The 99.681 s partial Linux result
alone is 154.5 times the entire 0.645 s target in the Mac product cell.

#### Program completion and session ownership

The extra 19.532 s between `dbadad6d` and `d6043c34` bought zero
additional verified modules. Both lifted 108/181 and 524,954 ops. The
earlier rise from 76 to 108 accompanied intrinsic admission. Provider
settlement grew by 18.781 s including 6.452 s in propagation. The 14 solves
across 16 visits took 141 rounds in each run. Existing counters cannot
separate identical reads from changed writer premises between solves.

Discovery still walks demand per program. `ProgramScanCache` shares local
transfer facts but `discover_with` builds closure for the current roots.
The Python comparison is against main 7f170f2f96. Its measured demand
interval was 185.461 s under cProfile (above). A shared loop shape alone
does not prove identical repeated keys.

**Compiler self-profile on molt-linux.** Run `b7b08592` at `07b106f904`
emitted 2,493,855 events for 3,547 programs. First 2,750 in 1,628.504 s,
all rows in 1,935.137 s (545.57 ms/program). SQLGlot took 143.748 s
inside the compiler, 143.814 s through its newline. All 3,549 rows including
hello and SQLGlot matched `d6043c34` after removing timing, scratch roots
and the newly measured heap field. The unprofiled control above remains
the throughput measurement. This run produced 752,619,191 bytes of corpus
events. The time difference includes load and instrumentation.

Durations in seconds are inclusive. Counts show successful computations
over distinct keys. The three rejected parses and 88,209 rejected module
lowerings are timed but excluded from computation counts. SQLGlot had
73 lowering refusals. The last column counts work after a key's first
successful computation in the corpus. It is an upper estimate of possible
savings for that stage alone. Do not sum nested intervals.

| Stage | Corpus s | Computed / keys | Factor | SQLGlot s | Computed / keys | Repeat s |
|---|---:|---:|---:|---:|---:|---:|
| Read | 0.966 | 12,517 / 4,304 | 2.91 | 0.011 | 185 / 185 | 0.360 |
| Parse | 7.121 | 12,514 / 4,301 | 2.91 | 0.101 | 185 / 185 | 5.688 |
| Bind | 2.844 | 12,514 / 4,301 | 2.91 | 0.053 | 185 / 185 | 2.279 |
| Provider | 26.559 | 538,041 / 2,516 | 213.85 | 0.338 | 1,254 / 1,254 | 24.997 |
| Settle | 1,671.845 | 3,547 / 3,547 | 1 | 139.781 | 1 / 1 | 0 |
| Demand | 1,343.069 | 26,985 / 26,985 | 1 | 136.237 | 14 / 14 | 0 |
| Initializer | 74.858 | 27,981 / 19,975 | 1.40 | 1.886 | 366 / 366 | 39.617 |
| Lower | 76.331 | 8,597 / 2,667 | 3.22 | 0.335 | 108 / 108 | 11.270 |
| Lift | 111.591 | 225,135 / 25,346 | 8.88 | 3.106 | 3,281 / 3,281 | 94.597 |
| Verify | 12.809 | 225,135 / 25,346 | 8.88 | 0.322 | 3,281 / 3,281 | 11.007 |
| Serialize | 0.084 | 3,547 / 3,547 | 1 | 0.00036 | 1 / 1 | 0 |

The 1,252,186 reused provider decisions and 56,944 reused imports are
separate from repeated computation. SQLGlot reused 4,839 decisions.
Seven SQLGlot demand waves spent 31.015 s without parsing or evaluating
an initializer. One spent 4.398 s without even consulting a provider.
All 14 catalogs differed, so the profile does not establish that all
those differences changed a consumed answer. The 366 initializer
contexts span 141 module names. The largest measured repeated interval
is lift. The corpus drops modules outside the current graph and retains
one context per resident module. A returning context loses its verified
body even when its dependencies match.

| Stage | PORTED? | CONTRACT |
|---|---|---|
| Read, parse, bind | Main's `_ModuleResolutionCache.read_module_source`, `parse_module_ast` and `source_publications` also scope work to an operation. The Python repetition rate is unknown | Observe each source location until invalidated. Parse and bind once per text, dialect and support roots. |
| Provider | Yes, `_discovery_pass` and `_ModuleResolutionCache.resolve_module` also query while growing the graph | One decision per ordered roots, importer context, target and spelling until an observed file or missing candidate changes. |
| Demand | Yes, `drain_source_demands` calls `PythonSourceDemands.drain` during discovery (185.461 s above) | One least reachable closure per program over valid transfers. Revisit only dependents of changed facts. |
| Propagation | Python drains activations via `PythonSourceDemands._activate`. Equal duplication is unproved | One contribution per activation and context per fixed point. Revoke it when a premise ceases to hold. |
| Initializer | Python summarizes via `summarize_module_initializer`. Context multiplicity unknown | One transfer per admitted source, observed policy, argument lattice and read bindings. |
| Lower | Main's `_lower_module_serial_with_context` is also program-scoped. Keeping just the last context in `Compiler.shared` is specific to Rust | One result per source generation and consumed declaration, writer and layout facts. |
| Lift and verify | The fragment verifier is specific to Rust | Verify each emitted function once per admitted binding context, preserving symbol resolution and the lifetime of referenced definitions. |

Proposed session boundary, awaiting review. First give each admitted
source generation one immutable summary of declarations, symbolic import
demands, namespace effects and parameterized transfers. Next give each
provider and initializer result its actual read set, including misses.
Invalidate dependents on a changed answer. Finally propagate deltas from
each program's own roots. For withdrawals reset affected strongly connected
components before growing the least fixed point again. Never share a
program's live writers merely because another entry imports the same module.
Require selector permutation, isolated closure and writer withdrawal to
agree in diagnostics and verified IR before adopting the change.

**Current conformance at 7666fcf280.** The consumer-built release-fast
compiler on macOS arm64 produced 3,544 partial programs, three source
refusals and zero internal failures. **0/3,547 full CPython matches.**
71,235 of 153,752 reached module occurrences lowered, including 62,051
reuses. A module reports its first refusal, so new refusals can become
visible behind a resolved one. There were 77,901 statement refusals,
4,615 declaration layout refusals and one expression refusal.

| Cell | Wall s | Discovery s | Demand s | Verified modules | Ops/program | Bytes/op including heap | Live allocations/op |
|---|---:|---:|---:|---:|---:|---:|---:|
| Differential | 1,088.769 | 942.225 | 736.566 | 71,235/153,752 | 71,166 | 249.84 | 1.301 |
| SQLGlot | 94.807 | 90.235 | 87.682 | 130/181 | 1,112,162 | 250.50 | 1.359 |
| Hello after SQLGlot | 0.521 | 0.284 | 0.179 | 10/26 | 10,053 | 251.31 | 1.325 |

The corpus took 887.710 s to row 2,750. SQLGlot still required 14
demand solves and refused 37 statements and 14 module layouts. All
three cells use 216 inline bytes per op. Hello reports internal time,
SQLGlot time to newline. These measurements use a different host and
compiler profile from the Linux control. Nine Linux farm admission
refusals yielded no matched comparison. The macOS evidence is
`annotation-darwin-tbD6N7sT` in the front-half progress directory.

All 3,544 partial entries hit the same 16 refusals as hello.
Four assignments update attributes and two unpack a value. Five deletions
require namespace deletion. Three conditionals and one try report their
outer statement. One declaration rejects an inlined comprehension local
(`_collections_abc`, CPython 3.15.2 gives `co_varnames == ('_name',)`).
Programs overlap across rows.

| First refusal | Programs | Module occurrences |
|---|---:|---:|
| statement / Assign | 3,544 | 28,157 |
| statement / Delete | 3,544 | 26,121 |
| statement / If | 3,544 | 16,055 |
| declaration_layout / Module | 3,544 | 4,612 |
| statement / Try | 3,544 | 4,588 |
| statement / For | 654 | 1,519 |
| statement / AnnAssign | 900 | 965 |
| statement / ClassDef | 276 | 277 |
| statement / With | 152 | 152 |
| statement / Assert | 40 | 40 |
| statement / AugAssign | 10 | 10 |
| statement / While | 6 | 6 |
| statement / FunctionDef | 5 | 5 |
| statement / Raise | 4 | 4 |
| declaration_layout / FunctionDef | 2 | 2 |
| statement / AsyncFunctionDef | 2 | 2 |
| declaration_layout / ClassDef | 1 | 1 |
| expression / If | 1 | 1 |

Before 7666fcf280 the Linux function layout refusals included 1,522 occurrences at heapq:58
and 1,388 at functools:92. Both use nested displays inside stringized
annotations. Discovery now derives their spelling from the decoded tree in
one traversal. A subscript takes a tuple without outer parentheses. A
tuple used as one element retains them. The target's string representation
owns quotes. An unverified child refuses the entire projection. No call
is evaluated to recover a missing spelling. The new macOS count has two remaining function layout refusals and one class layout refusal.

The invariant is equality of published annotation text, stronger than
round-trip parse equality ([Rendel and Ostermann, Haskell 2010](https://www.informatik.uni-marburg.de/~rendel/unparse/rendel10invertible.pdf), reference only).
CPython 3.12.16 through 3.15.2 agree on the projection witness
(PSF, Python/ast_unparse.c). Ruff a7ba68b (MIT) remains the parser.
Its AstUnparse mode groups subscript tuples differently and its default
mode preserves source quotes, so neither is a spelling authority.

Three more programs fail source admission on unreachable patterns.
After every module lowers, the corpus entry must join declarations and
initializer symbols, verify the complete image, run the selected backend
and compare execution with a valid CPython oracle. None of the 3,547 rows
reached that comparison. A fragment alone cannot supply a pass.

The earlier Linux profile remains the field occupancy control.
Live storage at first lift in `b7b08592` counts owned vector capacities
and boxes including nested allocations. It excludes allocator overhead,
shared interners and churn. The differential mean includes references to
reused imports. No layout change is implied by this measurement.

| Cell | Ops/program | Inline bytes/op | Heap bytes/op | Total bytes/op | Live allocations/op |
|---|---:|---:|---:|---:|---:|
| Differential | 54,944 | 216 | 34.00 | 250.00 | 1.296 |
| SQLGlot | 524,954 | 216 | 34.73 | 250.73 | 1.371 |
| Hello after SQLGlot | 10,053 | 216 | 35.68 | 251.68 | 1.325 |

| Field | SQLGlot | Hello |
|---|---:|---:|
| `ops` | 524,954 | 10,053 |
| `direct_allocations` | 654,723 | 11,863 |
| `nested_allocations` | 64,989 | 1,460 |
| `origin` | 111,341 | 2,413 |
| `runtime` | 37,491 | 371 |
| `callee` | 3,425 | 85 |
| `definition_facts` | 0 | 0 |
| `exact_result` | 0 | 0 |
| `routing` | 13,888 | 430 |
| `exception_frame` | 149,930 | 2,670 |
| `name` | 23,586 | 481 |
| `simple_ir_var` | 12,489 | 168 |
| `simple_ir_out` | 238,905 | 4,364 |
| `source_span` | 0 | 0 |
| `source_site` | 479,365 | 8,806 |
| `source_op_index` | 520,534 | 10,035 |
| `boxed_payload` | 58,968 | 1,312 |
| `argument_custody` | 7,987 | 224 |
| `simple_ir_results` | 4,346 | 55 |
| `operand_buffers` | 168,041 | 2,723 |
| `result_buffers` | 251,563 | 4,449 |

#### Measuring the compiler

Set `MOLT_CORPUS_REQUEST_PATH` to a fresh absolute path on a local
stdio compile for a directly replayable admission. It contains absolute
paths, so retain it as local evidence. It refers to live sources. Compare
input witnesses before interpreting a replay. For a revision already
stored as JSON, the first command below projects the same request.

Use an unused file under the run's evidence root. The compiler owns one
JSONL writer for the session. Worker A can request the frontend stop for
retained TIR bytes or optimization for the existing pass-delta records.

```sh
jq '{target_minor,target_sys_platform,filesystem,through:"frontend"}' revision.json > request.json
MOLT_EMIT_PASS_DELTA=1 MOLT_PASS_DELTA_PATH="$PWD/events.jsonl" molt-backend --corpus < request.json > rows.jsonl
python tools/pass_delta_dashboard.py events.jsonl --self-profile
```

For a diff add `--before prior.jsonl`. Repeats count computed events
per distinct typed key, excluding reuse and refusal. Intervals nest and
must not be summed. Source keys use text digest and support roots within
one target session. Provider keys include the ordered resolver context
and external admission policy. Initializer context IDs distinguish live
source generations, callbacks, opaque activations and exact argument
policies. Demand keys fingerprint the ordered catalog, provider answers
and roots. These IDs are diagnostic, never proof of semantic equality.
Compare repeat factors across runs, and individual keys only under
matching context assignment. A changed input that was never read can
still make two keys differ. Module emission includes source and initializer
inputs. Per-function verification records op occupancy, owned vector
capacities and box sizes. Exclude allocator metadata, shared interners,
spare block slots and allocations already released. Use row footprints
when counting references to reused imports.

Use `through: "optimization"` and `MOLT_TIR_TRACE_FUNC` for a selected symbol.
Read `tools/opt_explorer.py passes events.jsonl --function SYMBOL --tir`.
The pass manager's `PassStats.elapsed` supplies the interval and the
existing TIR printer supplies the body. A pass can intentionally occur
more than once on a changing function. Inspect its deltas before claiming
redundant work. The series is the ordered stream of managed pass boundaries,
not a replay of inlining or a record of all module transformations.

[measureme](https://github.com/rust-lang/measureme) (MIT/Apache-2.0),
[pprof](https://github.com/google/pprof/blob/main/proto/profile.proto)
(Apache-2.0) and [incremental computation with names](https://arxiv.org/abs/1503.07792)
motivate one stream with stable work identities. Sampling alone cannot
count exact duplicate solves. The translation validator now shares the
pass reader. Existing `profile_hotspots` measures guard telemetry and
`profile_source_extension_set` measures extension production. Python binding flow,
source closure and frontend hot-pass scripts still measure live Python
producers. Retire each with its producer. None read this Rust stream.

Count tracked physical lines including blanks. Exclude generator manifest
outputs, generated Rust suffixes and dedicated Rust test modules. Count
inline tests. Each source belongs to one stage. The Python scope is the
frontend, compiler analysis, type facts, callable source and CLI rows of
`tools/frontend_burndown.py`. Charge mixed files to the primary owner.
Discovery includes Rust discovery, capture and owner scans. Lowering includes
the backend body and initializer emitters and CLI function records. Preparation
includes addressed program, backend input, image and protocol. Held compilation
includes IR, verification, passes, TIR, native backend, ABI and emit. Dispatch
includes remaining backend process, artifact publish and build record. The
launcher and host process belong to entry, LLVM link and prepared link to
link. External LLVM, Cargo and the runtime library itself are outside the line
count. In particular, zero Rust toolchain lines here says nothing about the
implementation language of Cargo.

#### Declaration ownership on the public graph

Protocol 50 replaces the second syntax wave in module analysis. The
selected revision issues its lexical inventory before canonicalization,
its publication facts before support pruning and its executable function
index after pruning. The body query carries that revision's target, path,
normalized text key, package and support roots. The compiler checks these
against its held source. Byte generation remains a separate build input.
A relative import implicitly reads the module's package binding before its
import effect. Discovery uses the same SSA reaching definition, exceptional
edges and callback invalidation as a global read. An exact string takes
precedence over the loader even when the entry has no lexical parent.
Execution still checks the spec and runs the import protocol. See pinned
CPython 3.15.2 `Python/import.c` (PSF), `resolve_name`, and
`tests/differential/basic/rel_main_pkg/entry.py`. A module-wide last write
would redirect earlier imports.

The CLI still captures raw bytes to bind its input record and Python leases.
Only a remaining text reader decodes them. Standalone syntax clients retain
a separate request for sources outside a held program.

This removes 147 authored Python lines (146 net including the protocol
projection). The old second request was in `module_analysis`, so attributing
the whole graph time to it would be wrong. Count syntax waves, source rows,
program response bytes and emitted bodies together. Moving declaration
cost into discovery can increase ready projection cost. Check combined
wall and memory before claiming a win.

[Build systems à la carte](https://doi.org/10.1145/3236774) (ICFP 2018),
[miniAdapton](https://arxiv.org/abs/1609.05337) and [rustc incremental queries](https://rustc-dev-guide.rust-lang.org/queries/incremental-compilation.html)
(MIT or Apache-2.0 for rustc, papers consulted only) motivate one dependency per consumed answer.
[Pyrefly steps](https://github.com/facebook/pyrefly/blob/main/pyrefly/lib/state/steps.rs) and [ty inference](https://github.com/astral-sh/ruff/blob/main/crates/ty_python_semantic/src/types/infer.rs) (MIT, no code copied) separate stages within a source revision.
One admitted view determines one declaration result. A second text-keyed cache would alias support choices.

### Historical Python counts

Run `python3 tools/frontend_burndown.py <commit>` from the checkout to count the
tracked Python at any migration revision. The counter reads Git blobs through
Git's line-counting diff and uses that revision's generator manifest. Each
file belongs to one row. Lines include comments, docstrings and blanks.

Migration changes must have zero or negative net tracked Python lines across
the repository. Count generated projections, tests and tooling as well as the
shipping package. Report shipping and authored counts alongside that total.
When removing a producer requires adding more Python elsewhere, extend the
cut to retire its callers, adapters or duplicate data before landing it.
Use ordinary build and run witnesses that fail if the retired producer is
called. The process census records which entry points still start CPython.

### Discovery progress on 2026-12-15

HF-1164. An import write points to its alias. The parent statement supplies
the projection and timing. Reachability joins possible identities by union.
A deferred declaration retains its candidate and the unknown alternative,
so a provider constant cannot remove an edge before resolution. The scanner
still visits the import. Initializer emission and publication remain open.
The pinned CPython 3.15.2 resolver reads the target at use
(`Objects/lazyimportobject.c` lines 418–519, PSF license).

### Progress on 2026-12-14

| Authored Python lines from Git | Main `717d32d242` | Held front half `f97bfe6f2f` and cutover `c9c90aa3f9` |
| --- | ---: | ---: |
| Visitors, lowering, package and semantic analysis | 38,935 | 38,904 |
| Compiler analysis | 34,543 | 27,513 |
| CLI `frontend_*` | 5,842 | 5,425 |
| Type facts and callable decoder | 572 | 670 |
| Other CLI, including packaging | 132,748 | 124,541 |

The held Rust graph removes work from discovery. Retiring the last production
TIR-to-SimpleIR translation changes neither Python column. Whole-module
production, source and command admission, typed function and runtime identity
(HF-1086), the native driver and persisted dependency queries (HF-982) remain
open. The December 20 completion date passed, and
[the switch](#the-switch-adopted-2026-12-23) now sets the order. The target remains zero
Python producers and the matched cold and ready throughput goals below.

Before extending call binding, preserve activation and descriptor identity.
HF-1191 reproduces when the optimizer binds and inlines a loop call. A generic
call which happens to avoid inlining cannot qualify this case. The next measured
loss is the list construction loop in the string prefix and suffix cells (HF-1195).
The downstream report must distinguish a bound call from an unproved site
across warm and cold compilation, including cached code generation.

For a plain field, check all MRO owners and all ways of binding attribute
dispatch. Class creation can expose the class after its body completes.
Publish the initial layout version before callbacks so no callback write
can disappear into a later version floor. A guard cannot repair an
unguarded assumption about an exposed class. The [CPython descriptor guide](https://docs.python.org/3/howto/descriptor.html)
(PSF) gives the precedence rule. [Gradual Soundness](https://arxiv.org/abs/2206.13831)
motivates checking the boundary where a static fact meets dynamic code.

### Historical baseline

| Python owner at `e642d6d5c5` | Hand-maintained files | Hand-maintained lines | Generated lines |
| --- | ---: | ---: | ---: |
| Frontend visitors | 25 | 15,897 | 0 |
| Frontend lowering helpers | 37 | 19,500 | 5,578 |
| Frontend package and semantic analysis | 14 | 4,020 | 3,411 |
| Compiler analysis | 31 | 34,551 | 2,242 |
| CLI modules named `frontend_*` | 6 | 5,372 | 0 |
| Other CLI | 219 | 132,305 | 42 |
| Type-facts exporter (`src/molt/type_facts.py`) | 1 | 200 | 0 |

The frontend package totals **39,417 hand-maintained lines in 76 files**.
The same count at `e61f3e472e` was 39,417. Over that interval, the CLI rows
grew by 612 lines. CLI orchestration includes packaging and user commands
outside the lowering migration. The counter also reports every other tracked
Python file under `src/molt`, including the standard library. These broader
rows expose moves between packages. The source callable decoder has a
separate row at revisions that contain it.

The cold SQLGlot baseline captured 181 Python-produced module lowering
records, containing 7,139 emitted bodies and 1,881,413 operations. The
production source-to-body Rust count for that capture was zero. Emitted
bodies include compiler-generated functions. Record source functions and
emitted bodies separately when a producer owns only part of a module.

For each source-lowering landing, record the revision, workload and target,
Python and Rust body counts, module-cache hits, fallback or refusal reasons,
and operations emitted by each producer. Attribute a migrated body when the
ordinary build skips Python's body visitor and consumes the Rust-produced
body. Record native and Wasm output and the same workload's cold and one-edit
timings. A source count measures maintenance and a producer count measures
live migration; file moves or a downstream IR rewrite alone cannot establish
that a Python producer was retired.

The experimental whole-callable comparison used source checkpoint `669d37704b` and
an admitted release compiler. Both fresh generators produced identical module
headers and 7,139 canonical function records across 181 captured sources.
Semantic admission selected 764 Rust bodies in 84 modules, covering 16,219 of
1,867,915 published operations. The comparison recovered the recorded binding
and selection premises. Eight of the 764 accepted records differed from their
historical captures in both fresh generators. The checkout still contained
39,561 hand-maintained frontend lines, 144 more than the baseline.

On a separate two-file application, the experimental CLI built and ran native
and linked Wasm products with `--backend llvm` through cold, unchanged, edited
and unchanged builds. Both targets matched CPython in all four states. A source edit lowered
four callable bodies in Rust and two supporting bodies in Python. Three
unchanged modules reused 17 bodies. The next build reused all 23 selected
bodies. Only the experimental compiler reported these counts in
`frontend_parallel.source_lowering`. They include compiler-generated
frame-location instructions.

### Native product acceptance for the experimental producer

Experimental build `b2305303df` failed the five-import and SQLGlot
performance acceptance. Public Molt excludes both the experimental body
producer and its diagnostic counters. The multiline method position fix
and the revision-based Python census operate independently of that producer.

Each cell below is one guarded build on the machine and profiles described
above. Both compilers used the same runtime for each workload, the same
staged source paths and independent application caches. A no-op repeated
the cold command. The five-import edit changed the replacement in a regular
expression. The SQLGlot edit renamed an output key while retaining parsing,
optimization, serialization and Spark SQL generation.

| Native build | Public wall, s | Experimental wall, s | Public child CPU, s | Experimental child CPU, s | Public peak tree, GB | Experimental peak tree, GB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Five-import, cold | 39.31 | 34.65 | 19.11 | 19.27 | 3.085 | 3.294 |
| Five-import, no-op | 4.67 | 5.82 | 3.60 | 3.60 | 0.446 | 0.443 |
| Five-import, edit | 6.38 | 7.58 | 5.46 | 5.83 | 0.774 | 0.831 |
| SQLGlot, cold | 645.34 | 653.85 | 347.26 | 350.03 | 5.490 | 7.063 |
| SQLGlot, no-op | 22.66 | 19.95 | 13.58 | 12.36 | 1.566 | 1.600 |
| SQLGlot, edit | 89.30 | 106.70 | 19.98 | 20.44 | 3.531 | 4.017 |

The SQLGlot cold graph took 258.07 s on public and 253.28 s on the
experiment. IR lowering took 104.64 s and 124.63 s respectively.
The experiment assigned 764 of 7,139 bodies and 16,219 of 1,881,413
operations to Rust. Both cold SQLGlot executables were 61,990,440 bytes
and matched the independent output with SHA-256
`00c5fa84c975fa68abf28c2a92951fa5c966091c675e3b265c1d450444cd5125`.
The edited executables reproduced all 58,121 expected bytes. On public Molt,
370 of the edited build's 372 native worker receipts matched the cold build
in full, including their original process IDs. Measured
separately, cold SQLGlot guest execution took 2.18 s on public and 2.10 s
on the experiment. The matched evidence is
`source-frontend-20261202/native-product/matched-results.json`.

## Throughput milestones

The throughput target is 1,000× for named, reproducible product workloads.
Keep cold application builds, unchanged builds, ready source edits and guest
execution on separate clocks. The retained native SQLGlot comparison put a
same-result source edit at 36.167 s before retained planner optimization and
34.961 s after it. That baseline gives a 36.167 ms edit target. The earlier
matched cold application baseline above sets a separate 645 ms target.
Both exclude host compiler and runtime provisioning.
Use the actual supported launcher, matching producer and runtime generation,
and interleaved samples on the same quiet host for acceptance. Use orders ETL
as a held-out edit workload and a provider signature or effect change as an
invalidation control. Measure native and linked Wasm separately.

An edit should update a resident Rust program from the admitted source and
resolver changes. Compute the least affected import, binding, effect and
layout answers, including withdrawals and cyclic dependencies. Those same
answers qualify specialization and artifact reuse. Split settled declarations
and dependency facts from executable bodies. Hold an ordered manifest of
admitted code and linkage fragments, fenced by producer, target and policy.
Reuse a fragment from its current dependency answers before loading its body.
Decode and compile only misses, then publish the new manifest and products
atomically. Decide which link work remains from the exact changed fragments
and exported linkage, including native and Wasm target obligations.

A module's identity is a slot in the resident operation. Its source generation
and resolution evidence can change independently. A catalog edit stages only
its new or withdrawn inputs through the existing revision admission. Import
cycle analysis enumerates reached modules and their edges. When the observed
sources and lookup answers still agree, the compiler retains the settled root
and its already projected wire rows. File admission binds the selected providers
and unresolved candidates to those observations. Keep explicit controls for inserting an
unrelated earlier name, resolving a previously absent provider, withdrawing
that provider and refusing an invalid successor without invalidating readers
of the last successful revision.

Under step 6 of [the order](#execution-and-acceptance), the warm native stdlib partition is the first reuse cut.
`read_daemon_job_document` reads the addressed lease and shipped bodies, then
pins resident bodies. `PreparedLinkSession` obtains link requirements from
admitted declarations and symbolic dependencies while the resident wire stays
unopened. Downstream partition and terminal planning may still inspect bodies
even when the object or archive is current. Publish
symbolic declarations, reference and intrinsic contributions, and transport
validation facts from the admitted body. Use the same producer for compiler
fragments and shipped bodies. Re-resolve those contributions against current
symbols, code slots, registry, and root sets. Keep link-projection roots and
native partition roots distinct. If the existing stdlib archive manifest
and exact linkage and release obligations validate, keep its accepted body
handles unopened. A missing or withdrawn provider must invalidate the
affected partition. Fresh and retained builds must agree on exported
symbols, selected runtime requirements, and the linked program.

A mapped release LLVM relink of the two-file integer probe preserved
every file-backed Mach-O section byte. The runtime Rust object accounted
for 6.52 MB of its 7.22 MB instruction section. Linker liveness showed
that traceback caret extraction alone keeps RustPython's parser reachable.
The builtins initializer and application callable table separately keep
the public `compile()` parser entry reachable. Five traced tables total
1.08 MB for the two Unicode-name implementations. The parser's grammar
table accounts for another 223 KB.

The runtime parser's explicit Unicode 16 name table contains 40,013 names.
The runtime codec and Ruff carry identical explicit Unicode 17 names and
aliases. These tables have 457 additional names and four additional aliases.
The target must still control acceptance. Pinned CPython 3.12–3.15
distinguishes later names and case rules, and `unicodedata.lookup` can return
a named sequence that `\N{...}` refuses. Reuse one name payload only with
versioned acceptance and operation-specific lookup semantics. The name-table
census and CPython controls do not qualify Molt's guest behavior.

Bound those roots at their producers. Emit traceback anchors from the
compiler's existing parsed source and bind their reuse to the source
generation and traceback mode. Account for alternate source returned by
linecache or an import loader. Preserve the admitted public parsing API
and its observable diagnostics when deciding which runtime capabilities a
binary must carry. The link manifest should explain which root retained
each capability. Verify the smallest image and an independent guest that
actually uses the capability on native and linked Wasm.

Carry the mechanism into application groups from the same revision. Current
group keys are produced after terminal work and depend on finalized body
digests, checked providers, imported ABI, literal ownership and release
observers. The native archive can now retain a finalized wire alongside its
symbolic dependencies, using the existing preterminal identity and current
call and effect facts. Missing symbols or changed facts require the normal
path. For each ordinary batch after the metadata owner, ordered body digests,
declarations, provider commitments, linkage and the target environment can
admit the verified object before constructing the worker job. The metadata
owner and literal-cell partitions continue through the normal planner. This
retains terminal wires after the current module passes have run.

When terminal preparation reads a verified cache entry from disk, its
archive body retains the admitted read buffer. The cache and archive budgets
charge the backing allocation, including the envelope. Object reuse can
discard that buffer without copying its payload into a second allocation.
If the incumbent exceeds a memory-only write's read bound, a structurally valid
header reserves the key pending payload verification. A memory-only resident
entry checks the current disk header before reuse. A peer's later publication
with a different payload digest fences reads of that resident entry. Writes
compare the incoming payload with the retained body even while the entry is
fenced. Trimming the disk entry leaves the resident fence in force.
Quarantine requires two verified bodies with different bytes.

Retain the answers that established those keys and the typed
dependencies each group used. Validate those answers before opening the
group's bodies. A group whose provider changes must recheck from the
affected dependency, and an unchanged group's verified object must stay
pinned through publication. Moving the existing cache lookup earlier
without those dependencies cannot establish a hit.

Budget archive construction, linking and publication independently. Use the
current ordered archive and final executable to check behavior while testing
whether the development product can link and publish changed pieces against
stable admitted images. Compare fresh and retained output under the same
artifact policy. Admit a target-specific mechanism only when its relocation
and signing contract preserves deterministic output. In the retained SQLGlot
provider edit, only three of 377 ordered object outputs changed. The resulting
Mach-O changed 3,808 of 3,923 file pages at 16 KiB. Of 12,322 matching unique
text symbols, 5,984 moved by the same 412 bytes. Using the current link layout
for page-level publication would carry that amplification into the new path.
Five replays of the production link plan over the retained same-result
archive and shared images took 1.76–3.10 s in the driver, with a median of
2.67 s. The replayed executable matched the 58,114-byte reference stdout.
This is an attribution sample on a loaded host. Test stable placement or
independently linked images and count the bytes actually rewritten,
including relocation and signing metadata.

The native layout experiment held the edited text in its own section.
All 12,161 comparable text symbols retained their addresses, while 3,806
of 3,923 file pages still changed. One new runtime import moved 166 of
241 existing linker stubs. It changed 413,287 branch encodings that
continued to call the same symbol. Holding that import present in both
experimental links kept the stub addresses fixed and reduced changed pages
to 2,145. Both guest variants retained their expected output or exception.
Stable placement needs a contract for code, import stubs, data and
relocations together. Derive stable import identities from the existing
runtime ABI. Carry data and signing work in the same byte budget. The
controls replayed complete links over retained objects.

The same retained SQLGlot edits also ran with all 374 unchanged objects in
one signed executable and each revision's three changed objects linked in a
roughly 540 KB library. Both variants shared the 63,792,312-byte executable.
The successful guest reproduced 58,114 stdout bytes and the other returned the
expected provider exception. An orders ETL control used a single executable
for the stock, loop and signature variants. Each reproduced its CPython
output. The experiment chose the editable group from observed object changes.
Production must pick stable ownership before the edit and bind the executable
to the exact admitted library generation. A changed interface invalidates
the consumers whose approved relocation or call contracts it changes.

On the retained SQLGlot delta, three interleaved pairs gave a median
152 ms for the compiler driver and 132 ms for direct invocation of Apple's
linker. All six produced the same signed library bytes. An LLVM JITLink
control with assigned import addresses relocated the same three objects in
about 8 ms including process launch. The control performed no real import
resolution, signing, publication or guest execution. It diagnoses cost in
the native file link route and does not qualify a product speedup. Measure
a resident relocation path through the existing code owner with the live
ABI and independently retain the ordinary build's publication budget.

Five paired external APFS publications used the existing copy-on-write clone
and durable replacement. The ordinary layout needed 62.4 MB of writes and a
2.05 s median. Controlled stable layout needed 4.28 MB of writes and a
200 ms median. The presigned edit library cloned and published in under
1 ms in both variants. Exact signed products and guest behavior were checked
after each measured arm. These clocks start with the needed bytes already
available. The ordinary signed output still needs its own publication proof.

The Stratego compiler study demonstrates the split between separately retained
definitions and dependency-driven summaries. LLVM JITLink supplies a
relocation graph for in-memory development experiments. Wild's current
linker offers a full-link comparison and identifies incremental linking as
future work. Evaluate these against the existing dev runtime and stdlib
images before creating another image owner.
[Stratego compiler study](https://eelcovisser.org/publications/2020/SmitsKV20.pdf)
· [LLVM JITLink](https://llvm.org/docs/JITLink.html)
· [Wild linker](https://github.com/wild-linker/wild)

The product proof must fail if a hit starts Python, opens accepted unchanged
bodies, or runs whole-program TIR or archive planning. A write, a changed
call ABI, a replaced producer, a deleted provider and a missing object must
invalidate the affected answers. Compare each edit to a fresh build, with
CPython guest output and exact artifact equivalence under the deterministic
build contract. Report product wall time, source and body work, bytes decoded
and written, artifact jobs and linker work. A phase can land as a prerequisite
with its named consumer and proof. Milestone credit requires the normal
build path to demonstrate the end-to-end budget and eliminated work.

## Order

A source revision owns the lexical layout, the operations and the import sites for
each body. Lower the source once. Discovery follows the import sites and solves the
reachable writers, binding and call facts. Only decisions that depend on the graph
wait for that solve. This breaks the apparent cycle between HF-981 and HF-938.
HF-900 supplies the namespace proof for this same graph. HF-908 measures the work
the entire change removes from real builds.

### The switch (adopted 2026-12-23)

One switch replaces the route-by-route cutover (owner, 2026-12-23). This
section governs the order of work. Where another section of this document
states a different order, this section decides.

**Contract.** In: a Python 3.15.2 program in the verified subset, the pinned
stdlib sources and a target. Out: judged TIR for every unit, or the complete
list of typed refusals. A panic is caught per unit and counted as
`InternalFault`. That count must be zero.

**One path.** Rust owns source to sealed, judged TIR. A refusal is one closed
Rust type. It travels as a poison value, so later stages still run and report
their own refusals, each tagged ROOT or DERIVED. Lowering is typed by facts
(callee proven, layout proven, range proven), never by a syntax name. The
generic body of each operation comes from one semantics table
(`op_kinds.toml`, extended) through one generator. A case keyed on a name or
a shape must not type-check.

**The donor is text.** `src/molt/frontend` and `src/molt/compiler_analysis`
are frozen: lines may leave, none enter. `refuse_donor_growth` in
`tools/landing_receipt.py` refuses one, generated files excepted. Section 4.4
of the [landing design](landing_queue.md) owns where that check runs. Compare
behaviour with CPython only, through the judge and through the built program.
Never compare TIR shape with the donor. That comparison rewards a port. At
the switch the donor moves to a tree outside the product and does not run.

**Clean room.** One agent reads the donor and writes the sheet: contract,
cases deleted, derived bound, representation, prior art and one experiment
with its refutation limits. The implementer works from the sheet. A fresh
reviewer with no context reads the sheet, then the code. `land --fast`
refuses a compiler change without that recorded review. Main's settings deny
Edit and Write on both donor trees. They do not deny Read. The adopted design also asks for a hook
that denies the implementer reads of the donor tree. That hook does not
exist yet.

**Census.** The census (`--corpus`) is the work order. It has two columns.
REFUSED lists the mechanisms with no correct body, ranked by set cover toward
the flagship programs. ABOVE BAR lists the sites that are correct and miss
the performance bar of `AGENTS.md` for what the site proves. The ABOVE BAR
column is not built yet. The census must run as a gate while Python still
ships. It is not wired into `tools/proof_plan.toml` yet. The generic body is
itself a fallback that works. It removes the pressure unless ABOVE BAR gates
the flagship.

**Threshold.** The switch happens when hello and the flagship programs reach
judged TIR with zero ROOT refusals. Publication (step 5) must also work for
these programs, because the switch deletes the only other build path. A unit
that stops early hides the refusals of later stages. Zero refusals at an
earlier stage do not show readiness.

**Residents.** The Python driver (HF-982), the runtime toolchain and the link
step sequence work and decide no semantics. They stay in Python until a Rust
orchestrator takes their sequencing. The adopted design requires a ledger row
and an exit date for each. HF-982 is the driver's row, HF-1434 the runtime
toolchain's and HF-1435 the link step's. No exit date is set, because that
orchestrator has no design yet. The owner of whole-image binding names the
exit dates. An open defect
whose cause is in the Python driver waits for that replacement (owner,
2026-12-23). It stays open as one ledger row whose ending event is the
replacement. A wrong program result, a crash and a runtime or provider
failure are fixed at once.

**Before the switch.** Inventory the importers of the donor. The adopted
design counts 256 files by grep, about 30 of them in `src/molt/cli`, plus
generators and gates such as `tools/gen_protocol.py` and
`tools/check_stdlib_intrinsics.py`. Each gets one outcome: owned by Rust
output, deleted, or donor only. The source inventory, native package support
and provider-cycle consumers are accounted for below. The full lowering
and launcher census remains open.

**Import consumers on protocol 65.** The CLI holds the source revision.
The revision response carries its optional lowering plan directly. The
revision number occurs once. Unresolved imports, outstanding provider
queries and resolver context stay in Rust. The scheduler and its reuse
check share one immutable plan with its original import inventories.
Provider replacement cannot change the obligations in a retained plan.
The backend reuses the admitted Ruff program or requests exactly the missing
text. Its ordered answer binds each module, target, package and namespace
premise. An unreadable source is an explicit per-source refusal for the cycle
audit. A broken batch or a missing answer is a protocol error.

* Rust owns source import sites, intrinsic reads and facade evidence. The CLI
  completes star exports against the current providers. A source-only cache
  entry cannot establish that a package or a member still exists.
* Every source contributes namespace writes before filtering. A graph-wide
  unknown writer absorbs the per-module keys, even on a package with children.
  Only in that case can every module share the same scan view. Comparing all
  3,039 views across the four pinned releases found no difference. For a
  bounded writer each target still gets its own view. Other releases supply
  their member reads without building unused writer graphs.
* Native extension and external package support walk the same captured files
  they hash, including dotted parents. Extension providers attest statements.
  Native runtime roots also follow initializer calls. The provider audit uses the
  initializer projection and retains line witnesses. Explicit lazy imports
  stay in the package even without a read in the initializer. Relative
  statements read globals at their execution point. An explicit package
  operand uses ordinary name resolution, including class-local fallback.
  Joined candidates keep possible files without authorizing a static call.
  This projection cannot prove that a callback never runs.
* A call can have a runtime obligation and still need files. A reaching
  string and an exact package identify relative files. A known owner and
  known members survive an open `fromlist`. They cannot close the site or
  authorize static dispatch. A missing argument can take its default
  only when no expansion can supply it. With an expanded fromlist a
  dunder import may return the root or the named module. If several
  importers reach a call, each signature contributes files to one
  unresolved site. A class mapping can intercept an alias.
  The reaching store supplies file candidates through alias assignments
  and guarded member reads. An unconditional overwrite cuts off that path.
  Relative star statements retain every reaching package for export
  reads, even when the loader must select the owner at run time.
  Independently joined names and packages do not establish a pairing. The lowering schedule observes both positive
  and negative provider lookups independently of that site's obligations.
  A relative call through the current globals uses the same package
  observation in selection and scheduling. A known `*` still requires
  reading the owner's exports when sibling operands are dynamic.
  A package's initializer supplies possible files for this read. Only the
  graph can prove exports against foreign writes. Direct and indirect
  calls share the export reader. Indirect effects retain star owners
  through a pending provider lookup and revisit them when a provider
  arrives. A plain import does not activate the children. Provider-cycle
  checks count the export read at the importing site and leave deferred
  edges dormant. Only a demanded package star triggers the namespace
  writer check over the captured sources. Unread owners, unknown exports
  and possible external writes to `__all__` make the audit incomplete.
* The cache publishes the same typed inventory on a hit and on a miss.
  The classifier uses those sites directly. It holds graph-dependent
  expansions separately and never writes them back to the source record.
* The operation resolves source slots in request order. Projection shares
  the syntax worker loop, reads immutable revisions and returns results in
  request order. A singleton stays inline. Only the cycle audit requests
  breadth-first declaration locations. Absence differs from an empty list.
  The scope walk also collects star origins, eliminating a separate walk.
* The Python owner queue, transfer wire and separate file record store are
  retired. The Python import scanner survives as a differential donor. There
  is no production import of it. This leaves semantic lowering and artifact
  emission as separate switch obligations.

On arm64 macOS against `ecde597ab0`, five new operations per workload
through `SyntaxFactsTable.initialization_imports` gave the following medians.
The inputs were a single batch of UTF-8 sources, CPython 3.12.16 on the
host and 3.12 as target, with the compiler built before timing. File reads
preceded timing. Immediate, deferred and statement results agreed for
every module. The serial experiment omitted locations and predated the new
star fields. It took slightly longer than main. These timings cover
inventory alone.

| Workload | Main | Serial candidate | Parallel candidate | Reply bytes, main → candidate |
| --- | ---: | ---: | ---: | ---: |
| Installed SQLGlot, 184 modules | 620.58 ms | 641.87 ms | 259.89 ms | 339,033 → 235,512 |
| Molt stdlib overlay, 97 modules | 61.27 ms | 62.13 ms | 29.19 ms | 62,690 → 49,438 |

On arm64 macOS against `493f46a5b3`, with compiler products already built,
the 786-module classification on the reviewed source (`795eccc829`)
took 1.879 → 0.413 s with empty records and
0.995 → 0.173 s for the median of three warm repeats. The candidate sent
98 sources in one inventory batch and none on each repeat. The ordinary
syntax wave still admitted 782 sources on each run. The normalized status,
intrinsic, facade and unresolved outputs agreed on all eight runs. Parent
peak RSS across four calls went from 270,204,928 to 179,798,016 bytes.
These figures exclude compiler construction and child RSS. They measure
classification only. The full critical allowlist command took 24.20 → 3.51 s
in one warm comparison, including process startup.

**The switch itself** is one change. It deletes every crossing: the launcher's
hand-off of a build miss to `python -m molt.cli`, the `--stdio` and daemon
exchange in `src/molt/cli/syntax_facts.py`, the request that asks Python to
diagnose a source Rust rejected, the `rust_owned_modules` routing predicate,
the JSON projections and the donor's importers. No fallback stays on main.
The owner ruled on 2026-12-23 to assume that nobody outside the team needs a
working build in the red period.

Open: the switch deletes the hand-off that starts the resident driver. Before
the switch the owner of whole-image binding must state what starts a build
miss. That owner names an image builder (admit, bind, seal, judge, publish)
that the launcher calls. Two off-main experiments inform that work.
At `340041a431`, the image prototype reaches native publication but does
not feed bound answers back into bodies or judge the result. In the
solver at `fdf31676d7`, `import_for` can return a cached module before
checking whether the requester may see it. Replay both requester orders,
including parent packages. Compare site refusals and effects as well as
admitted modules. Reaching a resource limit must leave the run incomplete.
The [solver replay](discovery_value_flow.md#work-order-and-import-diagnostics-hf-1445)
also lost a relative import. Neither experiment establishes the launcher contract.

**Risks.** Poison handling touches every pass. A fact can encode a case
again under another name. A subtlety the donor handled can surface late,
after the donor stopped running. The census, the fresh review and the
CPython comparison are the checks for these three.

**Verdict in the red period.** The set of programs judged correct never loses
a member. No wrong result lands. Each landing shows work removed with
counters: modules, bodies, crossings, wall time and peak memory, on a held-out
workload as well.

#### Entry bindings at the fragment boundary (HF-1509)

The Rust corpus compiler retains the identity of each module-level callable
when its body enters the function vector. It joins that identity to the
stored value after decoration. Imported fragments need no such map. The
initializer publisher and entry binder consume the same classified effects.
The binder requires a successful write on every normal exit, at most once,
with the earlier writes ordered before it. An open namespace, a possible
writer or an uncertain final effect prevents selection. A conditional delete
does not prove displacement. Capturing a type parameter changes argument
custody even when the source signature looks ordinary.

The binder borrows the ordered local and foreign writer names and searches
each set directly. A finite foreign set includes escaped writes and keeps
their sites for diagnostics. A computed key opens the target for this
revision. Only a computed key can supply that witness. Entry binding then
refuses selection for every name without enumerating escaped stores.
Member and identity effects still apply. A new source revision can prove
the set finite again.

A candidate uses a fragment-local FunctionId. Only a verified fragment can
report it. An empty table means the entry was examined and has no rows.
A missing result means it was not verified. The whole-image solver must
revalidate the writer set and translate the ID with the owning module before
sealing. No candidate authorizes host dispatch. Keep the mixed publication
refusal until the switch. Extending its metadata would create a second
consumer and would leave the old discovery in the path.

#### Reusing verified fragments and refusals

One corpus invocation fixes the target, platform and pass selection.
For each imported module, retain the last answer under its held source
and full initializer context. A verified fragment keeps its bodies for the
image consumer. Compute its storage counters and index nonempty declines
once at verification. The profiler and the per-program report share that
measurement. Building a TIR module now projects body names directly into
the function table, without constructing a second vector of empty IR
functions.

A lowering refusal retains only its sites. Count those sites for every
affected selector and keep the missing lift and verification stages.
`reused` still counts successful modules. `timings.reused_refusals` counts
avoided lowering attempts and `footprint_us` accounts for measurement
separately from verification. Entry modules, invalid bodies and compiler
faults cannot supply an import answer. A failed publication clears the
retained set. The source fence still runs on every selector.

For an entry, the key must also identify the **same revalidated graph**.
A callable can lose eligibility when another module writes its name,
without any change to its own source or initializer layout. The compiler
retains a weak reference to the graph with the entry fragment. It can
compare that identity only inside this invocation, after validating all
providers and sources. Entry and import modes are distinct. Drop departed
modules at selection, clear answers on a rejected or unassessed entry,
and check the entire graph again at publication, including on hits.

The Rust compiler reads admitted sources, namespace premises and typed
delete sites directly. It needs the program-wide builtin writer analysis
only for candidate own deletes. Only wire clients request scheduling
closures and provider locations. On 2026-12-27 the CLI read the same
65-module chain in a 151,740-byte response, down from 159,952 bytes on
protocol 64. The remaining fields matched after removing the old wrapper
and unused fields. Python still drives the installed build.

On arm64 macOS, eleven alternating pairs of dev-fast processes compared
`--corpus` to `12dca22ba9` with target 3.15. Each process read one request.
Rows apart from timing and expected reuse counts and both summaries
agreed. The table gives median process wall including startup, median
selector time after the first, and median maximum resident memory.
These measurements stop before image binding or emission.

| Ordered file selectors | Wall ms before → after | Subsequent ms | Peak MiB |
|---|---:|---:|---:|
| Orders ETL ×12 through optimization | 1,856.3 → 183.4 | 152.899 → 1.096 | 33.11 → 33.34 |
| Orders ETL ×12 through frontend | 87.0 → 34.5 | 5.876 → 1.101 | 24.77 → 24.67 |
| Same entry and 64 imports ×12 through frontend | 78.1 → 72.0 | 2.355 → 1.797 | 32.36 → 32.23 |
| 12 distinct entries over the same 64 imports | 152.6 → 148.1 | 9.035 → 8.677 | 33.67 → 33.39 |
| Orders ETL, fib, dict comprehension and loop invariant shift twice | 54.7 → 55.1 | 2.691 → 2.704 | 25.41 → 25.52 |

Orders ETL lowered once instead of twelve times. Its first optimized
selector took 165.3 ms before and 165.2 ms after. The mixed run had no
entry reuse and shows no speedup. An edit introducing an imported writer
changed the entry from a callable candidate to dynamic dispatch. Removing
that writer restored the candidate. The graph fence runs in both cases.

On 2026-12-26, eleven alternating pairs of fresh dev-fast compiler
processes each ran 30 different file selectors per workload. Excluding
timings, all program rows and both census summaries matched `61dc9c612f`.
With one refused import containing 30 conditional annotations, lowering
calls fell from 61 to 32, median lowering time from 10.50 to 3.06 ms and
retired instructions from 1.62 to 1.48 billion. Median process wall was
90 vs 80 ms at 10 ms resolution. Importing `bench/pgo_training.py` took
1.52 vs 1.50 billion instructions. The held-out eight-module mix took
1.73 vs 1.72 billion and 100 ms both ways. Peak RSS differed by less than
0.1 MiB on each. These are fragment qualification costs. The experiment
says nothing about installed build speed or generated code quality.

#### Namespace writes shared by lowering and publication

Protocol 61 replaces the deferred-only field in each lowering row with
`binding_writers`. The Rust resolver projects the union of deferred writes
and the keys written through the initializer's namespace mapping. A computed
writer with no key bound makes the answer unknown. An empty set proves no
such writers. A read-only mapping lookup adds no writer. Mapping reach
(`own_namespace_line`) still controls dictionary materialization. The
discovery solver keeps the original ordered effects for source-order reads.

The source catalog freezes the bound once. Name lowering and the host
contract use that same set and the program's foreign-writer premise.
A wildcard import or an open program premise (reflection, code rebinding
or a frame-local writer) blocks direct host calls without a name-specific
proof. Publication checks parameter custody even for these exclusions. The contract retains excluded symbols, so the linker can
suppress stale public aliases. Its digest covers the decision. Adding a
writer must withdraw the export, and removing it must restore the same
answer as a clean build. Keep this invariant when the judged image replaces
the current compiler. The contract consumes no fragment candidates.

#### The exit status of a build

A build ends with 0 when it made its files, with 1 when it refuses the program, and with 2 for a fault.

- Only the content of a program that the build read gives 1. A capabilities file of wrong content is one, also when it nests deeper than the recursion limit of its reader.
- The request, the toolchain, the host and the compiler give 2. A path that is not there is a part of the request.
- CPython's finder treats a directory that it cannot list as absent at run time. A build that cannot read a directory cannot know the program, so it faults. The search asks for the initializer of a package by its path, as CPython does, so a package that it may enter and not list still builds.
- One module asks the host about a path (`molt_source_capture::host`). Its answer is *present*, *absent* or *fault*, and nothing makes one of the last two from the other. Clippy refuses every other way to ask in the builder and in discovery.
- Ruff's file database reads through the same module (`MoltSystem`). Ruff takes a refused path as an absent one, so `MoltSystem` keeps each fault, and the search asks for it before it takes the answer. A database with a fault does not serve the next request.
- `Ended::status` is the one function that has the numbers. `--build` and `--library` both use it.
- The toolchain owes a module only if the package above it is the toolchain's own. A file of the program that comes first on `sys.path` is the whole of that package.

### Execution and acceptance

State on 2026-12-23: the route ends at verified fragments. The next work is
step 3.

1. **Produce bodies from the canonical tree.** Use lexical storage for every
   owner, preserve a callee across argument evaluation and bind from the resulting
   SSA identity [in TIR](#where-call-binding-lives). A new assignment target uses
   its evaluated address throughout the store. A fast local can hold its original
   argument, a later binding, or the missing sentinel. A path without a store
   cannot inherit another path's initialization. Count first refusals by owner,
   then test the product's separate decisions about layout, captures and dispatch.
2. **Prove which names can change.** Keep the [namespace semantics](verified_namespace_premises.md#design)
   and the graph solve together. An observed mapping must remain readable.
   A possible writer invalidates a binding. Model both effects when the observer
   can also mutate. A computed own store publishes its value to the possible keys.
   A later invalidated read joins the original candidates and their replacements.
   Follow a value into a written formal, a bound mutator, a foreign mapping and a
   writable frame before using this distinction at the callback and builtin
   consumers. Keep the open-writer and unknown-owner cases conservative. Exercise
   PEP 562 cache reads from both sides of the module, rebinding, forwarded writes
   and a real builtin fold under the same revision.
3. **Bind the whole image with one solve.** Steps 3 to 6 are the
   integrator's order of 2026-12-23 under the adopted switch. The value-flow
   solver is the stage after fragment verification. It binds what a fragment leaves open: imports,
   globals, attributes and callees across modules. It hands on typed ids
   (module, body ordinal, site), never spellings and never its own value
   numbers. Its result is immutable, and one accessor answers every later
   question, so a read can be recorded. It replaces the held resolver, its
   waves and the demand loop. The old discovery gets no new diagnosis,
   measurement or cache, and it ends at the switch. SQLGlot's computed dialect
   imports have to reach the actual providers. An unresolved site requires a
   located diagnostic, as a refusal of the one type.
4. **Seal and judge.** Seal the bound image and run the judge on it. Hello's
   judge output must equal CPython 3.15.2's. This is the first behaviour
   verdict with no Python in it, and it is the unit the threshold counts.
5. **Publish.** Hand the sealed image to the back ends and link. Build hello
   with the donor imports forbidden, and state its exit code and first output
   line. Compare native and linked Wasm results with CPython, and compare
   retired instructions and runtime calls on the receipt programs and a
   held-out client. Measure cold, ready and edit work end to end.
6. **Add reuse to the same solver.** A sealed library layer and a per-program
   delta are the solve with stored layers, not a second mechanism. They follow
   the first judged program. Exercise cold, retained and edited builds,
   including removal of a provider and replacement at the same path. A stored
   fact records every process-state cell it read, an absent `sys.modules`
   entry included. This extends the initializer rule in
   `discovery_value_flow.md`, "Reuse stays monotone", to every stored fact:
   the read below happens in a called function, not in an initializer.
   Exercise two programs that answer one library read differently:
   `dataclasses` reads `sys.modules.get('typing')`, so a program that never
   loads `typing` and one that does must each get the right `ClassVar`
   answer. The read happens when a class is decorated, not when
   `dataclasses` is imported: decorate one class before `typing` loads and
   one after.

   **The release ships this library layer.** The owner approved shipped scan
   summaries (the
   [stdlib plan](../spec/areas/compat/plans/stdlib_lowering_plan.md), "Stdlib
   summaries are a toolchain artifact") and raised the priority of the
   library work (2026-12-18). To ship the compiled objects too is the
   integrator's design of 2026-12-23. It has no critic record. An installed
   Molt must not compile the standard library on the user's machine for its
   first program. Each object carries the facts that its compilation
   consulted. The link checks them and compiles again only the bodies whose
   facts the program breaks.

   No shipped layer is on main now. Main shipped stdlib source requests from
   `5d3af87aa4` until `4f69625f3f` deleted them. The facts half was then built
   twice, and neither landed. In the source layer of 2026-12-18 (design
   `d2462c7152`, code up to `9922fa7148`, on `lane/reflected-demand`) a second
   application opened, parsed and scanned no library file. Its library part
   took 1.147 ms to map, validate and relocate, and 1.586 ms with selection
   and demand (Darwin arm64, 149 forced occurrences, not the product). Its
   product switch (`bf46055b98`) refused hello. The value-flow solver replaced
   it: a program delta there takes 1.3 to 2.5 ms in memory, and the load of
   the sealed state is not measured. Read the source layer as donor text.

   The shipped objects half is not built. The local cache already reuses
   library objects: a second program that imports `functools` compiled 0 of
   12,875 library bodies. What remains is to ship the objects, so that a first
   build compiles none ([discovery_value_flow.md](discovery_value_flow.md),
   "The trace").

   The baseline before the switch, not a removable amount: these are whole
   phases on the path the switch deletes. Measured on main `1daaabffa3` (2026-12-24, ARM
   guest under load, dev profile, Cranelift, tools built, run
   `20261225T010750Z-e4f5f13f`): a tiny program reaches 388 modules and
   1,133 standard-library units. Cold it takes 123.6 s: discovery 34.3,
   lowering 10.3, code generation 72.3, link 2.1. Unchanged it takes 51.0 s:
   discovery 29.5, lowering 9.9, code generation 4.5, link 1.9. After a
   one-line edit it takes 54.5 s, of which discovery and lowering are 42.
   In the unchanged and the edit run, code generation reuses 1,133 of 1,133
   units. In this run discovery and
   lowering cost almost as much unchanged as cold.
   That run recorded build phases. A diagnostics request or `--verbose`
   leaves the resident route that users get (`defer_link_policy` in
   `src/molt/cli/build_pipeline.py`, HF-1436), so its unchanged and edit times
   are not user times. In one run on main `edf1c4308e` (2026-12-23, ARM, run
   `690d6395`) an edit of a program that imports `datetime` took 14.0 to
   14.6 s and an edit of hello took 1.8 s. With `--verbose` the `datetime`
   edit took about 47 s on the same day.

The schema for the crossings that remain until the switch lives in
`runtime/backend_protocol.toml` (version
45 for source bodies and their tuple sites). Change the shape there and
generate both language bindings
and the daemon version together. The filesystem and namespace branches assigned
overlapping version numbers to different shapes. Importing a generated file from
either branch would silently split the contract.

### Reuse of earlier work

This subsection lists donors of the discovery that step 3 replaces. Read
them as donor text for the solver. Do not extend that discovery.

The discovery cut uses the resolver, import sites and publication fence
from the work through `0c5b3f9c79`. The later work through `cc698cbd58`
supplies the provider worklist, namespace transfers and application
integration. Both feed the existing source owner and callable publisher.
Regenerate the common schema instead of merging the donors' incompatible
protocol files. The separate fuzz workspace needs the filesystem dependencies
from `671b2d1026` as well as the Python identity leaf.

### Filesystem and namespace publication

Until the switch the Python driver supplies these inputs. After it the
resident driver, and later the Rust orchestrator, supplies them. That
orchestrator has no design yet.

The driver supplies ordered roots, SDK membership, registry exports,
admission policy and support roles. The Rust owner resolves entries and
settles provider demand, namespace writes and callable publication against
the same captures. A changed provider or changed bytes can invalidate a
decision even if the importing source stayed fixed. The driver can assess
a rejected source only against its physical path and digest. Decode and
parse checks in the owner constrain which answer it accepts.

A fresh revision starts with no known foreign writes or opaque activations.
The solver adds each newly reached writer and escape. An unknown activation
set already admits every caller, so settlement cannot recover the exact
receiver in a closed module from that seed. The owner initializes this
state once. The caller supplies the selected runtime's intrinsic mask.

An import statement and a string passed to the import machinery have
different grammars. The SQLGlot graph queried `sqlglot.dialects.return`.
That name can be missing or name a source even though an import statement
cannot spell it. For ordinary dotted identifiers use ty's runtime resolver.
For string components outside that grammar, reuse the same Ruff database
and package, file and namespace probes that serve top-level modules. Each
child sees just the selected parent's locations. Lookups cannot introduce
path separators or change roots. The location differential now includes
keyword names such as `tests/differential/basic/lambda.py`.

Three questions give different results for a dormant import. A provider
selector returns a location without activating an entry. A lowering plan
can require that location to generate a function. Only a reachable import
executes its module. The plan must record a missing or refused package even
when its caller never runs, and a repaired package can admit a child without
changing execution reachability. The lookup differential uses the first
query. The program differential compares actual CPython imports to the
selected graph.

A constructed object keeps its class origin across bound method selection.
Declared writes, argument escape and unresolved stores constrain when the
compiler can use the origin. Calling one method makes that member and
applicable protocols reachable. Scheduling every method on construction
pulled `math` into the minimal dataclass graph. Computed import arguments
can also be slices of literals supplied by the caller. Retain those values
through argument binding, but keep an open demand for recursion that can
grow a new string without bound.

The cut from `09bb77b750` through `ee99741d2c` removes the Python graph
replay, graph discovery and source demand modules. Across 46 files under
`src/molt` it removes 16,800 lines and adds 1,805. These counts describe
ownership. The [edit comparison](#local-transfers-across-edits) below
measures the later Rust route on the same workload and host.

The source request acquires the build's selected compiler process before
graph construction. The daemon holds one accepted filesystem revision.
Each new client checks the complete selection policy and target, then
replays provider reads, including absences, and checks source captures.
A competing publication cannot replace a newer graph. Per-build state
remains local to each connection. Writing the final output still requires
its own source fence. The one-shot compiler has no cross-process reuse.
After the 122.70 s edit below, `0c5de8358e` moved the existing scan
owner to the workspace. An edit still rebinds policy. Unchanged files
can carry their typed tree across connections under the same parse view.

The class of a constructed object flows through source values and bound
formals. A member store can shadow a method supplied by a base. An
unresolved base or computed store and access to the instance dictionary
also prevent a closed lookup proof. Publish the affected class definition
in the namespace premise, including classes with no methods of their own.

### Synchronous source bodies

The compiler selects a function by its source coordinates and lexical
scope in the admitted tree. The Rust scope table supplies frame slots,
capture order and execution kind. A synchronous definition or lambda
with no cell or free-variable slots requires a published body. If the
record is absent or disagrees with the frame, stop at the declaration
with the file, coordinates and symbol. The visitor can still emit
closures, suspension bodies and compiler-generated code. Those cases
have distinct counts. In-memory callers supply the original source
through `prepare_source` so the same producer can issue their bodies.

A cell-free function can *create* a class, closure or suspended task.
Its declaration stream includes the child code, code-slot relocations
and the evaluation of decorators, defaults, type parameters and
annotations in their Python scopes. Class variables and task cells
use the child scope's layout. A yield or await suspends the active
protected region. On resume, restore its handled exception before
executing a handler, cleanup or delegated send. A pattern failure
branches to the next case. Exceptions from user protocols still
unwind. The target minor selects the context manager lookup order.

Class hierarchy publication also supplies the flags used by match.
Following CPython 3.15.2 `type_ready_inherit` in `Objects/typeobject.c`
(PSF license), the dominant base supplies match-self and the first
collection in the C3 order supplies the sequence or mapping category.
Sealing a builtin's constructor policy missed ordinary subclasses.
At `d149f44e1b` eight cases matched CPython on Cranelift, LLVM and
linked Wasm, including fixed unpacking through an overridden iterator,
skipped stars on a shrinking sequence and two levels of inheritance.

A method load yields a callable and an optional receiver. The null
receiver marker cannot occupy a coroutine slot. The symbol-table walk
records the last suspension in each lexical entry. A change while
visiting the operands, after visiting the callee, identifies a method
whose receiver must enter the argument builder before those operands.
Defaults and the first iterable of a generator expression run in the
current entry. The deferred child body has its own entry. An inline
async comprehension propagates suspension to its parent. Ordinary
calls keep the pair until the call. Context exits that cross suspension
use the same receiver capture.

A suspended handler target lives at a task offset. Its cleanup performs
checked stores, as do cells, global names and namespace entries. Park
the incoming exception and clear pending before such a store. A failure
in cleanup owns its own exception edge. On success restore the caught
state and propagate the original exception. Observing the pending
exception, acquiring an independent reference and clearing pending
all belong to one source position.

A template expression constructs an object even when all of its text
is literal. The CFG records this operation after its operands. Both
the inventory of providers needed by emitted bodies and the scan of
reached operations use the same implicit provider rules for templates,
type parameters and type aliases. The latter admits the module when
construction executes. An inventory entry alone cannot activate a body.

The task layout also owns generator-expression allocation. Through
Python 3.14 the iterator occupies the implicit parameter slot. For 3.15
the visible `.0` is the iterable. A hidden word holds the already prepared
iterator. Constructor, registration and poll share that layout, including
the closure prefix and the extent of the suspended frame. Updating `.0`
after creation must leave iteration on the original iterator.

The namespace solver identifies a mapping separately from a callable.
Forwarding a mapping preserves its owner and source position. A refusal
for an indirect write can then identify both the acquisition site and the
operation that exposed it. A possible writer still excludes a fold.

The GPU decorator consumes the ordinary CPU body's operations before
frame-location publication. A hardware projection can reject a nested
declaration independently of CPU execution. Only a generated declaration
such as a dataclass initializer factory gets a generated identity.
Compiler-provided intrinsic imports in a function bind the typed resolver
callable directly. There is no import hook or filesystem provider for
these synthetic members.

A literal import list can survive the import hook. CPython 3.15.2 can
give two functions, a constant default and a literal the same tuple
object within a compilation unit. Rebuilding on each call loses this
identity. Interning interpreter objects across sources would merge
unrelated owners. Rust numbers distinct constant tuples in dependency
order with the existing typed literal equality and publishes the
source-site indices with the bodies. The application bootstrap installs
the objects into interpreter-owned module slots. Nested functions read
the defining source's slot, including after the initializer returns.
Until the switch the mixed Python and Rust emitters consume the same indices.

A tuple used just once as the immediate value of a module assignment
or expression can stay at the use. A second equal site promotes both
to one slot. A parent constant needs its child in a slot even if the
parent itself is evaluated once. Defaults, imports, loop bodies and
calls can all need the same identity. The slot order follows first
demand in the reverse syntax walk and never depends on hash iteration.
A CPython 3.15.2 syntax census found 117 unique immediate values among
126 such literal sites in 2,055 parseable Lib files, 777 among 798 in
3,545 differential files and none in 76 benchmark sources.

The existing integer dictionary increment operation needs a stable
receiver and key across the lookup and store. The source emitter
requires proved local reads and preserves the general statement
otherwise. The shape census found six updates across 2,055 parseable
pinned Lib files, 164 across 3,545 differential files (153 generated
siblings) and one across 76 benchmark sources. The benchmark's
attribute key does not satisfy the local proof.

Inline comprehensions follow CPython's `codegen_push_inlined_comprehension_locals`
in `Python/codegen.c` and `inline_comprehension` in `Python/symtable.c`
(PSF license). The outer iterable runs in the enclosing scope. A class
namespace stops there. A captured target gets one fresh cell per evaluation.
For a local, save and restore the old cell on both exits. When a captured
target shadows a free variable, CPython saves the fast slot but makes the
new cell in the free slot. Each activation can therefore see a different
cell after the comprehension without modifying the function's closure.
An annotation evaluator may share its source node with the comprehension.
Use the lexical scope to determine the host frame.

A source method reads the receiver at the point of use. The TIR
`exact_receiver_fields` pass handles generic lookups and guarded fields
from the same class stamp. A writer through the frame invalidates
forwarding. Rebinding the name of a class cannot invalidate the identity
of the original statement or redirect a lookup on an existing instance.

The body issuer runs before the module owner seals its class models.
Rust records the global read and call coordinates and the operation
index. It captures a field receiver with the object operand, before
an augmented assignment can replace the local. A reaching constructor
must survive the home join. An ordinary parameter annotation supplies
no receiver identity. The method descriptor supplies the declared
receiver and the namespace premise can prove exactness. A backedge,
a write through the frame or a possible class reassignment invalidates
the corresponding proof.

Protocol 47 carries the allocation, direct initializer entry, parameter
store and field instructions with the frame. Binding fills the existing
class statement stamp, version, offsets and callable symbols. It uses the
same constructor, field projection and release proofs as module statements.
The captured callable remains operand zero on guarded calls. A direct
initializer instead adopts the allocated instance in that position. An
unproved call keeps the original runtime protocol and exception edge.
Binding resolves optional aliases before locations are sealed. Frames
without a selected relocation retain the original encoded operations.
This avoids rewalking a Python body or requesting a second lowering pass.

#### Constants are image data

Second form. A critic read 7b39554597 and asked for twelve changes; this text has them.

**End state.** A constant is an object the compiler writes into the object file. Loading it is an address. No code
builds it, no cell guards it and no slot holds it. This holds for `str`, `bytes`, wide `int`, `float`, `complex`,
constant slices, and every tuple and frozenset of constants, in library and user code, on every backend. The canonical
objects (the empty `str`, the Latin-1 characters, the empty tuple) are among them, one of each for the process. It is stage B of
[call_anatomy.md 4.9](foundation/call_anatomy.md) (HF-856, first slice of HF-673), and this sheet is its design.

**Refuted if**, with every source wired, a program still runs one instruction to build a constant, or if the image costs
more start-up time than the builders it removes.

**Finding.** `molt_isolate_bootstrap` builds every constant tuple of every listed module before the program starts.
No other program can reuse that function.

| Fact (ARM; a `functools` user lists 388 modules) | Value |
| --- | ---: |
| Operations of the bootstrap at code generation | 34,874 (24,592 with `lane/partial-escape-line`) |
| Time of `partial_escape` on it, before that lane | 31 to 46 s of each second build |
| Start of hello, release: 388 modules / 5 modules | 59,332,017 / 41,869,761 instructions |
| Bootstrap share of that, callees included | 20.1 M / 13.3 M (weak) |

The last row is weak: callgrind gives some functions of these runs many times the program total, and I did not trace why.
Its difference, 6.8 M, is the most the tuple constants of the wide program can cost. The other 10.7 M of the 17.5 M gap
has no owner yet. **So the first step is to split both starts by phase.** If constants are not among the largest rows, the
order of this work changes.

**Why it can be data.** The header is 16 bytes: type number, count, flags, size class, auxiliary kind. It holds no
pointer. The immortal count exists. A `str` keeps its text inline.

**Ownership before sharing.**

1. *Hash secret.* A string caches its hash in the object. The primary runtime and its isolates share a single lazy
   seed under the primary lifetime lease. No heap, dictionary or capability grant moves with it. A new runtime
   lifetime needs fresh object hash state. Never serialize a seed or a cached hash into the linked image.
2. *Canonical objects.* Each `RuntimeState` has its own slots for them. They become image objects, and the slots go.
3. *Wide `int`.* Its digits sit in a Rust `BigInt`, in memory of its own. It gets a layout with the digits inline.

**Design.**

1. **One emitter.** `molt-codegen-abi` turns a constant into bytes plus the list of words that hold addresses. Its
   layouts are the ones the runtime reads. No backend knows a layout. For each kind, a test compares the emitted bytes with
   an object the runtime builds; the link checks `HEADER_LAYOUT_FINGERPRINT`.
2. **The link step writes the region.** A compiled module lists its constants by content and refers to them by symbol. The
   link step knows every module of the image, so it writes one region: each `str`, `bytes` and number once, each tuple once
   for its source and slot. No object format has to merge duplicates.
3. **One relocation form.** An address word needs 16 tag bits, and Mach-O's chained fixups keep 8. So the region does not
   use the formats' own pointers. It holds offsets from its base, with the tag, and a bitmap of the words to adjust. One
   loop adds the base at load, on every format. A WASM main module has a fixed base and runs no loop; a side module runs it.
4. **Names.** Identifier-like strings must be the interned objects. The region carries a sorted index of them, and the
   intern pool reads it before it adds a string. A dev build links the library as an image of its own: its index comes
   first, and the application's region does not repeat a name the library has.
5. **Frozensets.** A table of numbers has a fixed order. A table of strings depends on the secret, so its order is known
   only at run time: the image holds the members, and the table is ordered at the first use. This is the one kind with
   work left at run time, and the refuting measurement counts it.
6. **What may change on an image object.** The hash word, the side-cache and ASCII bits, and the header bit that says a C
   view exists. Nothing else: the count is immortal, the collector does not track it, and teardown clears none of its bits.
   Today the shutdown of the intern pool clears `INTERNED` on immortal strings it does not own. That goes.
7. **Readers.** A Rust body takes the address. The Python front end takes no new line, so
   `molt_module_constant(slot, index)` stays for its bodies, over a table of addresses in the region. **It ends in the
   change that deletes the last body the Python front end lowers.**

**Deleted, when every source is wired.** `source_constants` and `emit_tuple_constants`; the `constants` argument of
`application_entries::build` and its branches; `molt_module_constants_install` and its slots; the literal cells,
`molt_literal_cell_fill`, the test at every literal load, and `StringLiteralCellReady` with its readers; the canonical
slots of `RuntimeState`.

**Slices.** Each one is this mechanism with fewer sources wired.

1. One secret and one set of canonical objects per process.
2. The emitter, the region, the name index, and the tuple constants with their members. It empties the bootstrap.
3. Every `str`, `bytes` and wide `int` literal. It deletes the cells.
4. Frozensets, code objects and other start-up data (HF-673).

**What must stay true.**

- *Identity.* One tuple for each slot of a source, as now. Interpreters share it. PEP 683 allows that for immortal
  objects, and stage A already does it for literals.
- *Collector.* CPython tracks a new tuple and untracks one that holds only atoms at a collection. A differential must
  show what `gc.is_tracked` and `gc.get_objects` print for a constant tuple on 3.15.2.
- *Isolates.* A lookup with an image string must work in a second isolate that started with another state.

**The experiment before slice 2.** One region with a tuple that points at a string, on ELF, Mach-O and WASM, read by the
runtime in two isolates. Then the region of the 388-module program: its address words, the size of the bitmap against the
format's own relocations, the loop's instructions, the page faults and the wall time of the start. *Prediction:* the loop
runs under 0.5 M instructions; the region adds fewer than 200 page faults. **It refutes the design if wall time rises.**

##### Linked constant experiment (HF-856)

An arm64 macOS experiment used the 420 import source records from the
`importlib_default_finders_insert_first.py` image at tree `658e9993b4` and
the Rust tuple inventory at `256f66715e`. The 3,694 bootstrap tuple sites
break down into 3,303 source slots plus 391 module pools. Two isolates
read 3,297 slots from a writable Mach-O data region (303,800 bytes,
4,758 tagged addresses, 4,752 bitmap bytes). Each ran 4,643 successful
dictionary lookups using equal independently allocated strings. Before
seed sharing the second isolate missed an equal key with randomized
hashing. A fixed seed hid that failure.

Six slots still need five references to the canonical ellipsis and one
wide integer in `zipfile` (2⁶⁴ − 1). Resolve those by value kind. Do not
duplicate singletons or add a module-specific initializer. One tuple
and string passed ELF and Wasm layout readback. Wasm's global base was
624 bytes short of the exported region address. Resolve that address
from the final immutable global and its active data segment at link
time. Check the exact input bytes before applying tagged offsets once.

These experiments measured representation and host reads. They leave
the public build, canonical identity, linked guest execution, page faults
and cold wall time open. On CPython 3.15.2 the constant tuple was visible
in `gc.get_objects()` before collection and absent afterward, including
on bytecode import. Physical immortality cannot decide that logical view.

**Predictions, weakly held.**

- Slice 2: the bootstrap falls to under 60 operations, whatever the program lists. Hello with 388 modules runs 3 to 6 M
  fewer instructions; 6.8 M is the ceiling.
- Slice 2 saves 0.5 to 1.5 s of a 45 s second dev build. **It does not get that build under 40 s.** Discovery is the
  row that can.
- Slice 3: hello with 5 modules runs 1 to 3 M fewer instructions.

**Rejected.** *Build at the first read* and *build in the initializer*: both keep code that builds a constant at run time,
and slots to hold it. *The formats' own relocations*: Mach-O cannot hold the tag, and three forms would replace one.

**Wider, for the same region.** Builtin classes, names, code objects and module tables are start-up data too (GraalVM's
image heap). The phase split says whether they come before constants.

**Proof.** Differentials against CPython 3.15.2 for identity: a default and a literal that share a tuple; two functions of
one module; the same tuple in two modules; a module that runs again; two threads; an interned name against
`sys.intern` of a computed string.

### Observed coverage

At `0b7487ae03` on Linux AArch64, protocol 47 issued the same 62,275
pinned Lib owners with no refusals. The cold SQLGlot build reproduced
all 5,165 active selections and the same nineteen inactive definitions.
Of the 173 modules, 71 used Rust initializers. Rust emitted 6,036 bodies
and 790,732 operations. Python emitted 4,680 bodies and 661,221 operations.
All 483 closure refusals and 56 execution-kind refusals were outside the
cell-free synchronous class. Seven class programs, the import-hook case,
the fused loop and the frame mutation case matched CPython on Cranelift,
LLVM and linked Wasm in all 30 comparisons.

The table compares consecutive runs on that host. Both used a prepared
release compiler, CPython 3.12.16 frontend, LLVM native dev, full stdlib
and target 3.15. Each used an empty application cache, then a ready build
and an edit to the entry. Both matched CPython 3.15.2 on all three runs.

| SQLGlot measurement | Earlier route `d172d0eaf9` | Required Rust bodies `0b7487ae03` |
|---|---:|---:|
| Cold wall time (s) | 302.57 | 387.76 |
| Ready wall time (s) | 7.57 | 7.82 |
| Edit wall time (s) | 159.79 | 203.37 |
| Cold graph (s) | 133.38 | 167.91 |
| Cold IR lowering (s) | 36.67 | 34.73 |
| Cold held compilation (s) | 124.47 | 175.04 |
| Edit graph (s) | 144.71 | 186.76 |
| Cold peak RSS (KiB) | 2,248,116 | 2,781,872 |

The cold pair added 85.19 s. Discovery and held compilation account for
85.10 s of that difference, while IR lowering fell 1.94 s. These phases
overlap. The earlier revision alone varied from 242.54 to 302.57 s across
runs. The following comparison isolates the extra graph work. Throughput
qualification remains open.

#### Local transfers across edits

An edit starts discovery from current roots and a narrow writer premise.
Seeding the solve with old edges can keep an import cycle alive after its
last caller disappears. Provider resolution grows the catalog in batches.
Namespace closure then widens writer and activation premises. The old
demand table retained just the last premise per module and dropped
providers absent from intermediate catalogs. This discarded both the
narrow and the wider answers on the next edit.

The admitted revision now owns the local transfers reached across those
catalogs. Each query binds the module slot, immutable source, package
context, target, owner and finite arguments. A change to callback writes
must preserve every positive and negative binding answer the evaluator
read. A new opaque activation set requires a new projection when the unit
consulted that set. Code rebinding independently binds its own set.
Only requested answers enter the next revision. The solver still derives
provider admission, call edges and interprocedural flow from current inputs.

Rust issued 5,168 bodies and 568,200 operations at `d172d0eaf9` and
6,036 bodies and 790,732 operations at both later revisions. The cold
graph grew before IR lowering. Both earlier routes ran 14 demand solves.
Moving from `d172d0eaf9` to the required Rust route increased
fresh owner scans from 14,521 to 19,803. The solver now accounts for
exposed classes and writes through escaped mappings. A possible write
through the builtins mapping widened the canonical member mask from one
member to all members in the first closure. The second namespace widening
alone accounted for 5,184 of the 5,282 extra scans, rising from four
to 5,188. Of those 5,188, activation visibility alone
changed for 2,841, callback writes alone for 2,046, both for 300 and other
policy inputs as well for one. Only 193 of the 2,841 consulted activation
visibility. The foreign writer set grew from 587 to 607 names. Only
`source` was new in the generator and parser name tables. Each repeated
string-context evaluation solved the module again.

At `7b8703efcf`, that widening required 1,161 fresh scans, including
70 with finite strings instead of 1,769. Its scan and admission time fell
from 33.02 to 1.71 s in probes whose first solve took 40.38 and 40.09 s.
The cold build made 15,776 fresh scans. The edit still reached 100,742
owner queries in 14 solves, but inherited 15,774 answers, including all
4,675 string contexts. Only the edited entry ran again, once under each
of two premises. The ready build made no scans. Edit scan and admission
time fell from 189.14 to 0.26 s in the instrumented runs.

| Linux AArch64 product measurement | Required Rust bodies | With local transfer reuse |
|---|---:|---:|
| SQLGlot cold / ready / edit (s) | 387.76 / 7.82 / 203.37 | 268.89 / 7.18 / 34.01 |
| Graph cold / ready / edit (s) | 167.91 / 0.121 / 186.76 | 98.78 / 0.114 / 16.76 |
| Edit IR lowering / held compilation (s) | 3.52 / 5.25 | 3.04 / 4.72 |
| Cold IR lowering / held compilation (s) | 34.73 / 175.04 | 27.94 / 131.11 |
| Edit command peak RSS (KiB) | 2,434,368 | 2,434,072 |

These uninstrumented builds used the same fixture, invocation and host as
the preceding comparison. The edit appended a print to the entry. All
5,184 owner decisions agreed after normalizing checkout roots. Both builds
matched CPython on each input, including the changed 58,127-byte output.
Peak RSS for the whole farm job rose from 6.48 to 6.69 GiB. Those jobs
also built the compiler and the latter included orders ETL. Shared host
speed varied. The probes isolate the repeated work. The exact share of the
original 34.53 s cold graph increase and the cause of the change in held
compilation time remain unmeasured.

An independent orders ETL edit changed the loop limit from 60 to 61.
In instrumented runs, the same eight solves required 1,411 fresh evaluations
before and four after. The latter belonged to the two functions in the
edited file. Graph time fell from 0.825 to 0.214 s. The uninstrumented
candidate took 17.10 s cold, 3.34 s ready and 4.54 s edited. All variants
matched CPython, including the changed total of 194,614,400.
A separate provider edit switched the import in a re-exported function.
Both native graphs withdrew the old provider. LLVM, Cranelift and linked
Wasm reproduced the CPython output change from 22 to 18.

The instrumented edit spent 14.99 s settling the catalogs. The 467 calls to
`SourceDemands::collect` included 5.73 s revisiting call targets as import
sinks propagated and 3.20 s rebuilding declarations and member indexes
and observing reached units. Only the first observation of a scan adds
its flow facts. The uninstrumented edit spent 16.76 s on
discovery and 6.46 s on backend preparation.

#### Provider questions and symbolic bodies across edits

The print added to the SQLGlot entry contributed no source or member
binding to discovery. Yet the resolver reconstructed 14 cross-module
fixed points. Six initial provider rounds left 437, 48, 78, 10, 2 and 0
pending questions respectively. A wider namespace policy required five
more (95, 85, 22, 1 and 0). A further policy change,
additional machinery roots and the resulting policy accounted for the
last three. Two more catalog extensions for dormant lowering sources
already avoided a solve.

* The filesystem resolver still admits current paths and answers current
  provider questions from the roots. The discovery owner retains the
  reads that produced each set of questions, including negative lookups.
  A round number selects a candidate. Equal roots, admissions, policies,
  local scans and reached owner transfers prove the answer. The scan
  records a reached call site only if a source or member call consumes
  that fact. Changed sources must preserve the name slots and tree
  coordinates used by these facts. A pending round drops its intermediate
  flow graph.
  A changed answer reopens settlement from the current catalog. The
  next round must qualify independently, including after a withdrawal.
* Within a solve, a newly reached target registers its incoming argument
  edges once. Becoming an import sink wakes those callers. A new parameter
  partition wakes that target's callers, and growth of the finite literal
  domain retries previously unbounded arguments. This removes repeated
  collection over every call to propagate one new sink.
* The 7.18 s ready command spent 3.182 s in IR lowering. The frontend
  accounted for 2.028 s of that, including 1.035 s in the Rust
  initializer publication stage. Backend IR preparation took 1.069 s.
  There were 102 module hits, yet the driver still requested 77 program
  exchanges (19,585,473 response bytes) and opened 1,969 source bodies. The
  remaining phases included 1.357 s for entry and compiler admission,
  0.114 s for discovery, 0.034 s for analysis, 1.403 s for backend
  preparation (including 0.867 s for runtime symbols), 0.123 s for
  runtime setup, 0.396 s for linking and 0.109 s for sealing. The
  measured phases cover 6.72 s of wall time.
* Each parsed generation now retains its latest immutable symbolic
  publication. Each link consumes its own selection of digests. The
  initializer owner checks the exact source and invocation receipt and
  the import decisions the body consumed. Refused initializers and
  callable batches require the full fixed-import input and effective
  hook because refusals lack a positive dependency proof. The callable
  record must match the length and digest at the requested store. Final
  bindings remain local to the receiving program. Retaining symbolic bodies
  costs memory and opening a shared function for mutation requires a copy.

The clean Linux AArch64 product runs used the same SQLGlot fixture,
TPC-H input, LLVM native dev profile, full stdlib, filesystem read
capability, Python 3.12.16 frontend and CPython 3.15.2 oracle. The
counter runs instrumented separate builds of those sources.

| Product measurement | `7b8703efcf` | `e09580afe8` |
|---|---:|---:|
| SQLGlot cold / ready / edit (s) | 268.89 / 7.18 / 34.01 | 256.95 / 6.33 / 16.83 |
| Graph cold / ready / edit (s) | 98.78 / 0.114 / 16.76 | 89.47 / 0.108 / 1.105 |
| IR lowering cold / ready / edit (s) | 27.94 / 3.182 / 3.04 | 27.85 / 2.232 / 2.164 |
| Held compilation cold / edit (s) | 131.11 / 4.72 | 131.09 / 3.98 |
| Edit command peak RSS (KiB) | 2,434,072 | 2,439,120 |
| Orders ETL cold / ready / edit (s) | 17.10 / 3.34 / 4.54 | 16.29 / 3.26 / 4.32 |

Cold SQLGlot still reached 100,742 owner queries and evaluated 15,776
fresh rows. Calls to `SourceDemands::collect` fell from 467 to 131.
On the edit, all 16 provider steps qualified, two entry evaluations ran
and no cross-module solve ran. Orders ETL qualified all ten steps, with
four evaluations in the changed file and zero solves. An independent
provider edit changed a re-exported function's import. LLVM, Cranelift
and linked Wasm produced 22 then 18, matching CPython. Both native graphs
withdrew the original provider.

With discovery alone at `7c05a69d62`, SQLGlot still attempted 132 Rust
initializer lowerings and 102 callable batches on each of cold, ready
and edit. At `e09580afe8` cold did the same work. Ready ran neither
and edit lowered just the entry's callable batch. Orders showed the
same change from a baseline of 11 initializer attempts and 27 callable
batches. The 71 published SQLGlot initializers count results, including
reissues. Ready publication fell from 1,035 to 81 ms.

All six outputs matched CPython. All 5,184 owner decisions agreed
after changing only the checkout and fixture roots. Whole-job peak
RSS was 6.69 and 6.21 GiB including compiler preparation. These are
single pairs on a shared host. The counters establish which work ceased.

HF-908 stays open. This diagnostic Python driver command requests a
different output on each build and fresh diagnostics. It exercises
[the full driver path](build_early_cutoff.md#design). It does not
measure an identical-command launcher replay. Ready still opened
1,969 bodies (232,287 operations), spent 1.332 s on entry and compiler
admission, 1.089 s preparing backend IR and 1.417 s preparing the
backend. Backend preparation led the edit at 6.249 s, including
4.743 s in binary image analysis requested only when diagnostics are
enabled. A changed discovery transfer can still require a fresh solve
of the affected catalog.

#### Ready admission and diagnostic edits

The two ready requests have different contracts. The [launcher
record](build_early_cutoff.md#the-native-launcher-answers-an-unchanged-build-hf-250) binds the output path, arguments,
environment, inputs, lookup results and completed products. The native
launcher checks an ordinary build against this record before starting
the Python driver. The earlier 6.33 s measurement runs the driver directly,
asks for fresh diagnostics and writes a different output path
each time. Those requests still exercise admission, assembly and linking.
An output name can change linked bytes. Edit inspection was the largest
removable cost at 4.743 s, ahead of held compilation at 3.981 s and
ready IR lowering at 2.232 s.

| Owner and forcing input at `e09580afe8` | Ready (s) | Edit (s) | When the work ends |
|---|---:|---:|---|
| Driver entry and compiler admission | 1.332 | 1.287 | The launcher accepts the complete record before driver startup. A live compiler must still prove the selected tool and its source identity. |
| Discovery and module analysis | 0.140 | 1.137 | The import plan checks source and query witnesses. Only changed answers require settlement. |
| Frontend execution | 1.058 | 1.020 | Source and context digests select module records. A full diagnostic build still assembles their declarations and code slots. |
| IR assembly | 1.089 | 1.060 | Registry slots travel with Rust frames. Static cells still require program-specific dominance and alias decisions. |
| Diagnostic image reader | 0.195 | 4.743 | An identical request reuses the ordered report. A changed order or body needs a fresh ordered projection over the surviving observations. |
| Runtime symbols | 0.878 | 0.786 | Source and generation custody bind the native archive and its symbol file. The complete record covers both on ordinary replay. |
| Other backend preparation | 0.344 | 0.720 | Check object and stdlib contracts before accepting a compiled artifact. |
| Held compile and publication | 0 | 4.991 | A changed entry invalidates the application object. The timer includes 3.981 s in the held compiler plus request preparation, validation and publication. |
| Runtime setup, final link and seal | 0.609 | 0.644 | Reuse requires the admitted product at the selected output path. |

Rust publication adds 81 ms on ready and 66 ms on edit to the AArch64
phase times above. The remaining 0.60 s and 0.38 s include process
startup, teardown and work outside those timers.

Previously, one changed body made Python inspect every operation again.
The Rust compiler now reads the ordered function digests. For each new
digest it borrows the symbolic function from the publishing session if
available. Only the remaining bodies cross the verified MessagePack
lease. The compiler retains one completed generation of immutable
summaries and one pending selection per connection. Closing the
connection releases the selection.
A changed digest gets a new summary. The ordered report still streams
source and allocation sites through the original SHA-256 projections.
Combining per-function hashes would change the public digests. The
summaries cost memory proportional to the last program's attributed
sites. Ordinary builds without diagnostics have no image request.

The same sorted registry layout already reaches the ordinary callable
issuer and the full initializer. Keeping the slot on the typed global
read or store removes another operation scan. The layout participates in
publication admission. Changed referenced indices and newly resolved
misses change the executable bytes and therefore the lowering key.
The module record authenticates the slot-bearing observations with those
bytes. Rust source bodies carry no constructor or receiver relocations.
A call of a module-global name and a field of the first parameter or of a
constructed object stay generic operations (`call_func`,
`get_attr_generic_obj`, `set_attr_generic_obj`). Each such site publishes
a decline that names the missing fact (`call_target` or `field_layout`),
and the build diagnostics count them under `class_fact_declines` (owner
decision 2026-12-13, HF-1188). Class layouts and constructor plans move
into Rust discovery's closed-world declarations; then these sites bind.

The paired runs at `f5d66dff8e` and `595815cf98` used the same Linux
x86-64 host, SQLGlot fixture and TPC-H input, Python 3.12.16 driver,
CPython 3.15.2 oracle, release compiler, LLVM native dev, full stdlib
and filesystem read capability. Farm placement did not provide the
AArch64 host for this pair. Compare the columns within this table.

| Product measurement | Parent | Candidate |
|---|---:|---:|
| SQLGlot cold / diagnostic ready / edit (s) | 944.16 / 16.91 / 56.07 | 958.09 / 15.92 / 41.69 |
| Image inspection cold / ready / edit (s) | 13.679 / 0.437 / 14.965 | 4.071 / 0.356 / 0.950 |
| IR lowering cold / ready / edit (s) | 80.425 / 6.870 / 6.240 | 81.300 / 6.119 / 6.750 |
| Source frames and operations opened on ready | 1,969 / 232,287 | 1,023 / 183,119 |
| Edit command peak RSS (KiB) | 2,400,864 | 963,620 |
| SQLGlot identical launcher requests (ms) | 110 / 110 | 110 / 110 |
| Launcher output size (bytes) | 86,591,968 | 86,601,168 |
| Orders ETL cold / diagnostic ready / edit (s) | 49.54 / 7.83 / 14.23 | 46.16 / 7.87 / 14.23 |
| Orders edit image inspection (s) | 0.859 | 0.079 |

The launcher verified the edited output twice after publication. File identity,
size, mtime and ctime stayed fixed on each side. This existing cutoff skips
driver admission, discovery, assembly, compilation and linking. It does not
apply to the different destination and fresh diagnostics in the table.
All six products on each side matched CPython. All 5,184 owner decisions
agreed after normalizing just the checkout and workload roots.

Cold, ready and edit inspected 10,719, zero and two bodies. On edit 10,717
prior summaries survived. Orders inspected 1,287, zero and one. An independent
replay of the previous reader on the same edited IR agreed on every field.
All 102 SQLGlot module records hit on ready. Only one module visited the
Python frontend on edit. Worker timing now distinguishes a parallel hit
from the producer time it carries. Previously 42 parallel hits counted as
visits. Of 4,689 source bodies, the ready diagnostic still opened 889 for call
binding, 131 for code slots and three for resolved calls. No body opened
for global slot assignment. Independent decoding verified 10,734 global
accesses across 3,706 frames. On a separate edit, read and write slots
moved together from 3 to 4 to 5 and a prior miss acquired a binding.
LLVM and Cranelift agreed with CPython at each step.

The SQLGlot cold command took 13.93 s longer. Graph time grew from 333.92 to
343.62 s and held compilation from 429.08 to 433.37 s. Backend preparation
fell from 18.87 to 9.45 s. The remaining wall time includes work outside
these phase timers. One pair cannot establish the cause of the cold
difference or an end-to-end improvement on orders. On SQLGlot the largest
remaining edit stage is held compilation at 15.14 s. The diagnostic driver
still assembles IR in 6.12 s on ready. HF-908 stays open.

The release loop comparison used Callgrind instruction references on
Linux x86-64 and a separate runtime call census. The samples used
40,000 and 20,000 iterations. The following per-iteration values agreed
on both revisions. The map loop cycles over three inputs.

| Loop | LLVM modeled instructions | Cranelift modeled instructions | Runtime calls on each |
|---|---:|---:|---:|
| Direct `len` wrapper | 1,395 | 1,487 | 5 |
| `len` through a value | 357 | 443 | 1 |
| `max(map(len, ...))` | 11,697.591 | 11,837.591 | 20 |
| Held-out `abs` wrapper | 1,339 | 1,436 | 5 |

The raw entry-summary comparison failed in three cells. Over the sample
difference, direct `len` changed by +77 instructions in LLVM literal
cell fill and −12 in Cranelift function invocation. LLVM `abs` changed by
−25 in attribute lookup. Each differing call site executed once in each
sample. Entry self costs plus all outgoing inclusive costs reconciled
to each of the 32 summaries. The table uses self and recurring call
deltas. Those matched at every repeating call site, as did the separate
runtime census by entry. These are modeled instructions. Hardware
retirement was unavailable on this host.

The original Linux AArch64 host subsequently ran the same driver command
at `6969f17fd0`. The baseline is `e09580afe8` above, before the frontend
merge and class-writer correction. The x86-64 comparison isolates the
changes since that merge.

| AArch64 product measurement | Earlier baseline | After publication changes |
|---|---:|---:|
| SQLGlot cold / diagnostic ready / edit (s) | 256.95 / 6.33 / 16.83 | 254.31 / 6.32 / 12.60 |
| Edit inspection (s) | 4.743 | 0.457 |
| Edit command peak RSS (KiB) | 2,439,120 | 968,152 |
| Diagnostic ready IR lowering (s) | 2.232 | 2.301 |
| Orders ETL cold / diagnostic ready / edit (s) | 16.29 / 3.26 / 4.32 | 16.60 / 3.16 / 3.83 |
| Orders edit inspection (s) | 0.342 | 0.033 |

SQLGlot opened the same 1,023 source bodies on diagnostic ready as on
x86-64. Fewer opens did not improve AArch64 ready wall time materially.
Identical launcher requests took 30 ms twice at `6969f17fd0`. The
launcher already supported this cutoff. The edit inspected two bodies
on SQLGlot and one on orders. Held compilation led the SQLGlot edit at
3.75 s. All six outputs matched CPython and the earlier baseline.
GDB single-stepped the same 60 loop iterations on the two native backends.
Every count matched, as did all eight runtime call deltas.

#### Earlier coverage measurements

At `b103718dc9` the Linux x86-64 publisher issued bodies for all
62,275 pinned Lib owners under the canonical import hook with an empty
fixed registry. The exact set of path and source coordinates matched
CPython 3.15.2 across 2,049 compiled files, including 60,894 function
definitions and 1,381 lambdas. Every owner occurred once. There were
no unresolved or refused eligible rows. This checks body issuance.
The application checks below also exercise selection and generated code.

At `a88fad386d`, the Linux x86-64 release compiler built the full SQLGlot
pipeline for Python 3.15, LLVM native dev. The cold build lowered all 173
modules without a cached body. Of 5,184 source owners paired by CPython
3.15.2, Rust emitted 653 within initializers and 4,512 through callable
publication. All 5,165 active owners had one decision each. The nineteen
inactive definitions are the Windows branch at `_locale.py` line 10 and
the typing-only declarations at `os.py` lines 356–365 and `time.py` lines
73–112. CPython also generated 4,204 annotation evaluators. The additional
source owner since the earlier count is the lambda that defines `typing.Unpack`.

The emitted totals include other execution kinds, generated functions and
module work. Rust emitted 6,036 bodies with 796,599 operations, including
71 initializers. Python emitted 4,680 with 661,175 operations. The refusal
census reported 483 closures and 56 other execution kinds. Cold and ready
executions matched the oracle's 58,114 bytes. An entry edit also matched
the edited oracle. Wall times were 1,643.12 s, 37.78 s and 741.08 s, with
peak RSS of 2,671,372, 992,492 and 2,414,960 KiB. Cold graph
construction took 670.10 s, IR lowering 123.70 s and held compilation
726.66 s. The ready graph took 1.55 s. The edit rebuilt the graph in
680.30 s and spent 9.79 s on IR. The shared host and architecture
differ from the earlier run, so these times cannot establish a speedup.

The cutover differentials exercised templates, observable import
arguments, lambdas, generator expressions, closed receivers, exception
groups, delegation, type parameters, three pattern families, async
unwinding, class arguments, comprehension capture, attribute protocols
and two forms of method argument suspension. All 17 matched CPython
3.15.2 stdout on both native dev backends across the repairs and on
linked Wasm at `ab395c9653`. The asyncio unwind case matched all 1,365
bytes. These witnesses exercise execution paths. The Lib count above
measures issuance only.

On Linux AArch64 at `d172d0eaf9`, an LLVM dev full SQLGlot build against
target 3.15 compiled 173 modules with no cached bodies. The guest matched
all 58,114 CPython 3.15.2 output bytes. CPython code objects identified
5,183 optimized synchronous source definitions and lambdas without cells
or free variables. Rust lowered 5,033 through callable publication and 51
through Rust initializers. Of the rest, 63 hit a generator expression and
17 a lambda. Conditional compilation skipped 18 under `TYPE_CHECKING` and
one Windows-only definition. Another 4,204 optimized code objects were
generated annotation functions. The four missing records across *all*
execution kinds were two closure owners and their nested functions in
`importlib.metadata._functools`.

Cold wall time was 242.54 s and ready wall time 6.55 s. Maximum resident
sizes from GNU time were 2,237,012 and 943,144 KiB respectively. The
cold graph took 103.55 s, IR lowering 32.84 s and held compilation
98.24 s. Ready graph time fell from 132.78 s at `ee99741d2c` to 0.079 s
after the new client stopped repeating settlement. Appending a print to
the entry invalidated that result. The edited guest matched all 58,127
bytes. The edit took 122.70 s wall and 1,987,036 KiB, including 109.25 s
in graph construction. Separate runs on a shared host do not qualify a
throughput improvement.

The cold SQLGlot build at `b86ecc97de` assigned 843 emitted functions (56,076 operations)
to Rust and 10,461 (1,533,078 operations) to Python. The aggregate includes initializer
work. Adding its initializer detail again overcounts by 57 Rust and 13 Python functions.
Only 786 of 5,562 callable adoption decisions accepted a Rust body. Emitted functions include
synthetic code, and an absent source record bypasses adoption entirely.

At `ddb7b00788`, SQLGlot adopted 1,772 Rust callables. First refusals for call
binding fell from 2,287 to 80. The build matched 58,114 bytes of CPython 3.15.2 output.
Three cached modules preclude a cold comparison. Dispatch still declined 1,235 offers.

The cold LLVM dev full build at `db289d5fb7` compiled all 181 modules, including
16 Rust initializers. It emitted 2,292 Rust bodies (140,360 operations) and 9,009
Python bodies (1,433,475 operations). Linux AArch64 wall time was 362.10 s and
peak RSS was 4,636,216 KiB. All 58,114 output bytes matched CPython. There is
no matched timing control. The product accepted 2,220 callable offers. Dispatch
declined 2,179, source support 1,226, capture 194, frame layout 111 and call form
one. These counters cover attempted adoptions across all execution kinds.

Count synchronous cell-free source owners separately. Pair code objects compiled
by CPython against the actual worker paths, using opcode positions for same-line
definitions. Of 5,385 paired functions and lambdas, Rust offered 4,651. All
734 refusals had a cause, led by starred expressions (172), call binding (97),
name acquisition (90), list comprehensions (76) and imports (76). All 4,350
unpaired code objects were generated annotation helpers. Count adoption separately for each
paired owner, including owners in accepted Rust initializers.

For pinned CPython 3.15.2 Lib, including tests, pair optimized synchronous code
objects without cells or free variables with their function or lambda by name
and first line. This first pass excludes 35 ambiguous pairs, 11 files with
syntax errors and 1,037 unmatched code objects including 955 annotation helpers.

| Source | Rust offers among 62,240 pairs | Added coverage |
| --- | ---: | --- |
| `7de47787a0` | 27,624 | Lexical calls and loads |
| `da0db3726b` | 31,050 | Short circuiting, loops, raises, assertions and unbound checks |
| `8d9a2abb07` | 39,928 | Registered binary operations, assignment targets, numeric literals and assignment expressions |

Every other pair had a refusal. At `8d9a2abb07` the first causes included
7,474 with statements and 3,281 try statements. Both Linux AArch64 native dev
backends matched CPython on the control-flow and operator witnesses, including
the zero-trip unbound read that failed at `84c7199875`. Offers measure source
production. Adoption and emitted cost require the product checks above.

With opcode positions resolving those 35 pairs, `9e736b33bf` offered 49,077 of
62,275 pinned Lib owners. Native compilation exposed an exception-level mismatch
in `sys._current_stream`. Handler guards must acquire a level only on failure.
The fix in `db289d5fb7` initially left old guards in stored bodies because the
publication key omitted the new emitter. Cargo and the publication digest now
walk the same emitter, identity and lowering-model source trees.

At `89771c3dc4` the reused store emitted the corrected guards. Both native
dev backends matched CPython on eight protected-flow differentials and a
separate witness for cleanup replacement, loop transfers, captured builtin
aliases and local names colliding with transport identifiers. Allocate lexical
slots from the complete code layout before lowering reachable statements.
This preserves dead declarations and avoids a module-wide temporary-name
veto. Each synchronous final suite runs with its own region removed, so
a new transfer replaces the pending one and can only unwind outer regions.

At `f39335911e`, Rust offered 55,090 of the same 62,275 direct, cell-free
CPython 3.15.2 Lib owners. The census compiled 2,049 files. Eleven files
failed CPython syntax admission. Another 1,037 code objects had no direct
source owner, including 955 generated annotation functions. No paired
owner lacked a result. The first missing constructs for the remaining 7,185
were 2,362 class statements, 1,738 function definitions, 937 imports, 546
from-imports, 540 lambdas, 507 generator expressions, 290 matches, 129 async
definitions, 62 exception groups, 34 execution-kind refusals, 22 template
strings and 18 type aliases. These are body offers before graph admission.

Two independent defects affected calls. Positional
arguments must transfer their stack references to the call even if it fails.
Otherwise destructors in `args_kwargs_eval_order.py` run in a different order.
After `b3d79e32ba` both native dev backends matched CPython on all 17 selected
expression differentials. Do not drop transfer for a direct builtin when doing
so can reorder multiple finalizers. Separately, an immediate write in a module
initializer can change the builtin a previously defined function sees. The
[writer proof](verified_namespace_premises.md#design) must include it.

On Linux AArch64 at `d07213f706`, the cold SQLGlot LLVM dev full build
visited 181 modules with no module hits. Rust emitted 5,196 bodies and
549,780 operations, including 24 initializers. Python emitted 6,082 bodies
and 966,972 operations. The product matched all 58,114 bytes of the CPython
3.15.2 result. The admission path accepted 5,092 bodies, refused 167 layouts
and lacked 660 bodies across execution kinds. A separate pairing of CPython
code objects with source definitions found 5,210 offers among 5,385 eligible
owners. First refusals were 70 generator expressions, 45 from-imports,
36 imports, 16 lambdas and 8 nested definitions. The other 4,350 objects
were generated annotation functions. Offers do not establish adoption. The
next boundary is to publish callable bodies against the settled import and
frame facts and record the result for each owner.

That revision failed nine of eleven small review programs on each native
backend. At `6578cd181d` all eleven matched CPython 3.15.2 on LLVM and
Cranelift dev. Both class reads and writes use the active class mapping.
A method that reads the class before construction finishes checks its free
cell. A returning expression stays live through the final suite, including
the evaluation of a replacement return. A superseding transfer releases
the displaced value before unwinding the next region. Exceptional context
exit reads the stored traceback directly. Normal handler exit restores the
previous exception before clearing the target. An expanded call reports the
non-mapping type under the 3.15 contract.

A frame reference alone does not make the caller's locals writable. The
namespace summary follows a saved frame factory through local copies and
loops. A capture, a possible proxy store, an unknown callback provider or a
frame passed to opaque code can expose a frame. A metadata read cannot.
Reading a suspended generator's frame does not by itself select an active
caller. Uses of its locals or back link have their own consumers. At
`b1b65b7e61` the read-only uses in `types` and `logging` made the graph
discard argument bindings needed to follow computed imports. Two builds
omitted eight Spark and Spark2 modules. At `62ef5be495` both native dev
backends returned the changed value 99 through each of four direct and
indirect frame access paths, including a saved factory and two helpers.
The cold and ready products both matched all 58,114 oracle bytes.

The following pair used Linux AArch64, the full SQLGlot workload, LLVM
dev and a 3.15 target. Each revision first built a separate small program
to prepare its compiler and runtime. Both cold application caches started
empty. The ready measurement rebuilt the same application in its own
cache. Times are seconds from product diagnostics.

| Revision | Cold | Graph | IR lowering | Backend daemon | Ready | Cold peak RSS (KiB) |
|---|---:|---:|---:|---:|---:|---:|
| `4aa745dd67` | 401.46 | 211.51 | 45.55 | 132.60 | 11.82 | 4,638,440 |
| `62ef5be495` | 369.44 | 209.86 | 37.02 | 112.40 | 9.38 | 4,660,796 |

The earlier 497 s build included artifact construction. Trunk itself
required a compiler source build during preparation here, taking 70.56 s
in entry resolution. With artifacts prepared, cold entry resolution was
2.99 s on trunk and 2.54 s on the branch. Backend preparation was
5.42 and 4.62 s. At `62ef5be495` Rust emitted 549,916 operations and
Python emitted 966,972. Body counts and admission totals agreed with
`d07213f706`. The branch ran first. System CPU pressure during the
cold run totaled 6.76 s on the branch and 21.61 s on trunk. This pair
isolates preparation costs. It cannot establish a repeatable speedup.

At `ac4d201b17` the syntax response records whether the source owns
callable bodies. After initializer selection, one publication uses the
admitted import hook and registry facts to return bodies and refusals
together. A held initializer already owns its declarations. The call ABI
puts variadic positionals before keyword-only arguments. The frame keeps
CPython's order, with keyword-only names before the variadic name. The
mixed signature in `args_kwargs.py` checks both the result and
`co_varnames`. It and five other fixtures covering argument evaluation,
builtin replacement, module attribute hooks and import semantics matched
CPython 3.15.2 on both native dev backends and linked Wasm.

The earlier Linux AArch64 census at `ac4d201b17` paired CPython 3.15.2 code objects with source
definitions and lambdas in pinned Lib (`5e58eaad7c`). It used the first
decorator line and name, then instruction positions for 35 collisions.
Of 2,060 files, 11 failed CPython compilation. There were 62,275 optimized
synchronous source owners without cells or free variables. The separate
1,037 compiler-generated code objects include 955 annotation evaluators.
The Rust publisher classified every source owner with the canonical
import hook and an empty fixed registry. It issued 56,448 bodies.
First refusals were 2,408 class statements, 1,775 nested functions, 564
lambdas, 521 generator expressions, 292 matches, 129 async definitions,
62 exception group handlers, 34 generic functions, 22 template strings,
18 type aliases and two layout disagreements at assignments preceding
generic classes. These are offers. An application must also bind each
offer to its actual frame and demonstrate execution.

The no-change check (`build_early_cutoff.md`) and the rest of the CLI driver are independent
frontiers; they do not wait on this order.

Cargo and Molt answer different edit questions. Cargo keeps the pure discovery crate reusable
when only a downstream projection changes. The backend build owns the digest for syntax, owner
and executable-body publications. Its digest still includes the discovery and admission sources
that can change those answers. Replacing a publication input therefore invalidates shared facts
without rebuilding discovery. The checked Cargo units and the application edit receipts establish
these two obligations independently.

## Where call binding lives

For a positional source call, load the callee and use `CallFunc`. The IR
binds it from SSA identity (a closure-free `func_new` value, an init-dominated cell read) and
whole-program no-writer facts. No frontend classifies callees, and nothing checks agreement
with the Python binding index; CPython is the oracle. Stage status and receipts live in
[call_anatomy.md](foundation/call_anatomy.md), stage 3.

An ordinary global read uses the active compiled frame's globals and captured builtins.
Preserve the loaded object before evaluating arguments, including arguments that can change
the binding. CPython's CALL transfers every operand, including the callee, on both
success and failure. The expanded instruction holds the callee through the call.
The compiler's helper calls can borrow. A generated borrowing runtime entry requires
a proven builtin load or an exact SSA alias. For transferred operands, retain the
source instruction if two or more argument releases could be ordered. The builtin
itself is permanent. The four destruction-order failures at `0075fe41a9` in
`args_kwargs_eval_order.py` illustrate why the source emitter cannot assume a
borrowing callee. Follow the shared Python value
forwarding relation across frame stores and captures. Preserve publication and
reference custody even when the call folds. Only remove the load if all its uses folded. Passing
that object as an argument, forwarding it on an edge or returning it still needs the object.
An unproved namespace or an unknown receiver retains dynamic dispatch.

At `ddb7b00788` the fold bound the call but left one global lookup per iteration on
`direct_len`. On Linux AArch64 release the lookup cost about 1,200 instructions per
iteration on both backends. Removing the unused load at `7cd365564d` restored five runtime
entries per iteration. Callgrind measured 1,186.86 instructions on LLVM and 1,247.88 on
Cranelift against 1,186.90 and 1,248.23 at `8d13091c13` (40,000 minus 20,000 iterations).
This measures one bound client. SQLGlot at `d07213f706` had 1,647
refusals. Of those, 1,456 across 144 modules cited a possible computed or
indirect write into builtins. A reachable writer must remain a veto until
[the namespace analysis](verified_namespace_premises.md) proves its keys
or excludes mutation.

A positional call can have a different physical argument vector. The
generator derives the fixed prefix, surplus tuple and keyword-only defaults
from the same callable metadata the runtime binder consumes. Build a tuple
only for packed signatures, with the call's exception destination and no
additional async poll. Keep the original call for allocating defaults,
required missing arguments or transfers with observable release order.

On the same Linux arm64 release route at `41530a051f`, both backends
matched CPython on all four programs at 20,000 and 40,000 iterations.
The table uses the difference in Callgrind instruction references divided
by 20,000. Runtime entry counts come from separate instrumented binaries.
The baseline is `8d13091c13`.

| Program | LLVM before | LLVM after | Cranelift before | Cranelift after | Runtime entries before → after |
|---|---:|---:|---:|---:|---:|
| Alias of len | 2,734.30 | 298.00 | 2,802.55 | 420.95 | 2 → 1 |
| max over map | 13,100.10 | 10,986.01 | 13,218.23 | 11,135.39 | 22 → 20 |
| Direct len | 1,186.78 | 1,186.59 | 1,248.13 | 1,248.14 | 5 → 5 |
| Held-out abs | 1,125.87 | 1,125.69 | 1,188.69 | 1,188.65 | 5 → 5 |

The alias no longer calls the generic entry. The packed case at
`d07213f706` had regressed to 15,683.25 on LLVM. Binding both packed
calls eliminated two generic dispatches and two of three lookups. A live
lookup remains for the argument object. Alternating old and new binaries
twice at 50,000 and 250,000 iterations gave differences below 0.08
instructions per iteration in either direction for direct len and held-out
abs. These process totals include startup and shutdown.

The Linux x86-64 release comparison at `ab395c9653` used the same
baseline, programs, iteration counts and CPython 3.15.2 oracle. Each
instrumented and ordinary executable matched. These are Callgrind
instruction references per iteration and separate runtime entry counts.

| Program | LLVM before | LLVM after | Cranelift before | Cranelift after | Runtime entries before → after |
|---|---:|---:|---:|---:|---:|
| Alias of len | 3,025.24 | 357.43 | 3,083.16 | 443.04 | 2 → 1 |
| max over map | 14,018.98 | 11,697.24 | 14,123.26 | 11,837.95 | 22 → 20 |
| Direct len | 1,395.12 | 1,394.70 | 1,487.02 | 1,486.86 | 5 → 5 |
| Held-out abs | 1,339.22 | 1,338.89 | 1,436.07 | 1,435.81 | 5 → 5 |

At `b7bd2c51bb` the direct len loop cost six extra instructions on
Cranelift. The module acquired a unique tuple from the constant pool.
The hot generated text contained five more moves and one more jump.
Leaving the tuple at its single evaluation restored the original
module operation sequence. Two alternating comparisons at 50,000 and
250,000 iterations put the whole-process differences for direct len
and held-out abs between −0.040 and +0.054 instructions per iteration.
At 131,072 iterations the dynamic counts at hot addresses in the
generated text matched exactly, including remainders. Direct len took
488 instructions per iteration there on LLVM and 580 on Cranelift.
Held-out abs took 457 and 554. These figures exclude the runtime.
The table above includes it.

The AArch64 release comparison at `0b7487ae03` against `8d13091c13`
also counted native instructions between loop headers, including runtime
calls. Valgrind 3.26.0 could not decode a Cranelift vector store on this
host. GDB 17.1 used the core registers to step each executable after
48 visits to a loop header. Every nonsequential program counter transition
was a branch. The symbol-bearing and stripped builds had byte-identical
`.text` sections. The stepped and ordinary runs at 128 iterations and the
separate runtime census runs at 20,000 and 40,000 matched CPython 3.15.2.
The table gives the mean over two full input cycles, six iterations for
max over map and eight for the other three programs.

| Program | LLVM before | LLVM after | Cranelift before | Cranelift after | Runtime entries before → after |
|---|---:|---:|---:|---:|---:|
| Alias of len | 2,727 | 298 | 2,795 | 421 | 2 → 1 |
| max over map | 13,027.83 | 10,958.50 | 13,145.83 | 11,104.50 | 22 → 20 |
| Direct len | 1,187 | 1,187 | 1,248 | 1,248 | 5 → 5 |
| Held-out abs | 1,126 | 1,126 | 1,189 | 1,189 | 5 → 5 |

Direct len and held-out abs matched the baseline on every measured iteration.
LLVM whole-process Callgrind deltas across two alternating 200,000-iteration
comparisons ranged from −0.024 to +0.051 instructions per iteration.
Repeating these probes at `7b8703efcf` matched all 60 individual
instruction counts from `0b7487ae03` and the runtime entry deltas in
all eight cells. The run at `e09580afe8` again matched all 60 counts and
all eight runtime deltas against `7b8703efcf`. The measurements cover
these programs and inputs only.

### Names resolved once, and one class catalog

Owner, 2026-12-17: "No patches or special classes" and "We're anticipating
regrets, distilling, and building for the future." This section makes the
spelled form unwritable. A callee is a `Resolved`, a member is a `Symbol`,
and every class fact is a column of one table keyed by a class id. The
class lane's sealed layout ("Instance fields and method lookup") fills the
same row type for user classes.

#### The defect class

At `4a151d4447` the front half compares identifier strings in 83 distinct
lines of non-test Rust in 20 files under `molt-discovery`, plus 11 name
tables, and in 6 lines in 4 files under `molt-backend`. The count covers
`matches!`, `==` and match arms on a string literal; a line that matches
twice counts once. Each comparison re-derives a
fact that one producer already owns. The builtin certificate is the
example: `AddressedProgram` stamps it on each builtin load, but
`string_set`, `namespace_summary` and two emitter readers asked the
spelling again. `string_set` answers `{"a"}` for
`def f(set): for n in set(['a'])`, because its own resolver does not see
parameters. No consumer miscompiles on that fact today; the defect is the
second resolver.

#### Structure

1. **Symbols, in two typed domains.** A tree is built per source and stays
   resident by source digest across revisions. A single program-wide
   interner would make the tree's numbers depend on interning order, so a
   resident tree could not be reused in the next build. Two types carry the
   two domains, and rustc refuses to compare them:
   - `LocalSymbol(u32)` belongs to its source table. Lexical analysis
     records the mangled identifier once for the occurrence and reuses
     its ID for definition, classification and storage. The CFG builder
     fills a separate `ModuleTable.names` in evaluation order. A temporary
     relocation owned by `cfg::ModuleGraphs` maps lexical IDs to graph IDs
     on first use. Captures carry lexical IDs from their actual bindings.
     An event's reported location alone cannot identify its variable.
   - `Symbol(u32)`, one domain per build. The catalog generator reserves
     `[0, K)` with every catalogued spelling: builtin names, the member
     names of each catalog column, and the names the language fixes. Each
     is a generated constant (`sym::POP`, `sym::SUPER`,
     `sym::DUNDER_ALL`), the same number in every build. It replaces the
     demand solve's `Name::Protocol(DemandProtocol)`. Program spellings
     take ids from `K` in the build's join order. A change of `K` or of a
     catalog spelling changes the compiler fingerprint, which invalidates
     resident trees.
   - On joining a module to a build, catalog IDs relocate to themselves.
     Only the module's dynamic suffix needs a `Vec<Symbol>`, indexed by
     local ID minus `K`. The generated `sym::SPELLINGS` defines the order
     of a single lazy, immutable lookup index. A lookup can find a catalog
     symbol before the module uses it. Only interning marks it as admitted
     for that module's `spelled()` iterator.
   - Counters: `tree_intern` counts local interning calls and `build_join`
     counts program interner calls. Both appear in the build diagnostics.
     The demand solve holds no interner, so both stay unchanged while it
     propagates; its acceptance reads the two numbers before and after.
   - Strings stay only for messages, reflection and source projection
     (`Tree::spelling`, the local table's own spelling column).
2. **Resolution, once.** `ModuleTable.resolution` (`closed_world/resolved.rs`)
   is a column indexed by `NodeId`. It is a projection of the module's
   graphs: every read, write and delete event already carries the `Var`
   that `ScopeTree::resolve` projects from the occurrence, and the column
   classifies the source occurrence. A class definition may also carry
   multiple capture events with that node. The solver keeps them separate
   by storage, lexical owner and symbol, including the global fallback
   and a free cell of the same spelling. Inlined targets keep a lexical
   identity even when the host lends them a physical frame slot.
   - `NotName`: no graph event names the node.
   - `NotEvaluated`: a name node no code evaluates: a string annotation
     (`from __future__ import annotations`), a type comment, or the target
     of an annotation without a value. A missing lexical owner is
     `UnresolvedOwner` and cannot authorize a global load.
   - `Local { owner, name }` and `Cell { owner, name }`: the owner is the
     code object that holds the slot. Symbol analysis follows `nonlocal`
     once per lexical binding. The slot number is the name's index in that owner's
     `code_name_layout`, which lowering already builds per lowered owner and
     which covers the module code object too (`f0578f5d3d`). The column
     does not store slots: on SQLGlot (185 modules, 8,638 scopes) the
     layouts of every scope cost 9.0 ms against 61.6 ms for the tables, so
     filling slots eagerly would add 15% to every table for a number only
     lowering reads.
   - `Global(name)`: the module's entry; a load that finds it unbound falls
     through to the builtins.
   - `ClassNamespace { class, name }`: a class body's load or store. A load
     reads the class namespace, then the module's globals, then the
     builtins; never an enclosing function's locals. A load in an
     annotation scope inside a class body reads the same class first. A
     class body's `global` declaration loads past the class namespace and
     resolves to `Global`.
   - `ClassCell { class, owner, name }`: a class body's load of a cell
     (`LOAD_FROM_DICT_OR_DEREF`): the class namespace, then the cell.
   - `Builtin(BuiltinCandidate { symbol, class })`: a load of a catalog
     builtin spelling through `Global` or `ClassNamespace` storage. It
     names at most three slots: the class namespace (`class`, when a class
     body reads it), the module's entry and the `builtins` member. One
     optional class suffices: a load reads only the innermost class
     namespace, so the candidate needs no slot list.
   Counts on SQLGlot and on the census program (113 modules):

   | State | SQLGlot | Census |
   |---|---:|---:|
   | `Local` | 78,699 | 25,933 |
   | `Cell` | 3,565 | 715 |
   | `Global` | 24,575 | 12,033 |
   | `ClassNamespace` | 10,242 | 1,826 |
   | `ClassCell` | 84 | 34 |
   | `Builtin` | 8,889 | 5,668 |
   | `NotEvaluated` (string annotations, type comments, bare targets) | 13,155 (11,975, 1,043, 137) | 5,584 (5,210, 350, 24) |

   The column costs 1.6 ms on SQLGlot (2.6% of the tables) and 0.6 ms on
   the census program, and it calls no interner: `tree_intern` and
   `build_join` are unchanged (144,851 and 1,389,551 on SQLGlot).
   A source revision is admitted for one `TargetMinor` (`program.rs`,
   `ProgramSource`), and its scopes, table and layout are lazy fields of
   that admitted object. A tree reused under another minor is a different
   object, so a stale slot cannot reach a consumer.
   The callee, an `isinstance` operand, a class base and an `except`
   clause read this one table. `namespace_summary::builtin_at`,
   `string_set::module_binds` and the string resolvers in
   `closed_world/scope.rs` are deleted.
3. **A builtin is certified at closure, not assumed.** The column's
   payload is `BuiltinCandidate`: a load of a builtin spelling that can
   fall through to the builtins, carrying the builtin identity. It carries
   no premise object. It names its slots (the class namespace when a class
   body reads it, the module's own slot and the builtins module's slot),
   and their final writer sets decide it.
   - In the demand solve, a candidate load is a namespace read of
     `(module, symbol)` that falls through to `(builtins, symbol)`. Its
     value set always contains the builtin identity; a writer found later
     adds its stored values. Nothing is withdrawn, so no negative premise
     feeds reach.
   - A solve consumer that wants precision from a builtin (a call to
     `len` bound to its row) may use the candidate's identity as one
     member of the callee set during the solve. It may not assume it is
     the only member.
   - "This load is only the builtin" is the negative fact: no writer into
     either slot. The closing traversal certifies it:
     `certify(candidate, final writer sets) -> Option<CertifiedBuiltin>`.
     `CertifiedBuiltin` has a private field and `certify` is its only
     constructor; rustc rejects any other construction, tests included.
     Lowering reads only `CertifiedBuiltin`.
   - Until the constraint-graph solve lands, `certify` takes today's
     `foreign_writes` premise at the same place.
   Today's certificate (`builtin_bindings::lowering_fields`) already
   depends on `foreign_writes`, the names graph code outside the module
   writes into it. That is a solve output, so a certificate in the column
   before the solve would be circular. A parameter named `set` resolves
   to `Local`.
4. **No `&str` names in analyses.** The remaining migration moves spelling
   inputs to `Symbol` or `Resolved`. It covers `namespace_summary` functions
   `builtin_at`, `mapping_read`, `exposes_writer`,
   `namespace_accessor`, `mapping_write_scope`, `star_hook_use`,
   `binds_only_definitions`, `initializer_write` and the callee of `visit_call`.
   It also covers `string_set` functions `module_binds` and `builtin`,
   in `closed_world/cfg.rs`, `occurrence`, `read`,
   `write` and `delete`. Other remaining boundaries include
   `ModuleImports::members` in `symtable.rs`, the `method` parameter in `call_shapes.rs` and
   `builtin_shapes.rs`; and the generated `builtin_method_effect` and
   `builtin_identity`, which become arrays indexed by `Symbol`. The interner
   is the only string-to-id function, called once per identifier
   occurrence. File and dotted module paths (`filesystem.rs`, import names in
   `program.rs`) name files, not identifiers, and stay strings.
5. **Count.** Before: 83 lines plus 11 tables in `molt-discovery`, 6 lines
   in `molt-backend`. Target: no identifier comparison outside generated
   catalog code and no name table. One generated `FutureFeature` enum
   replaces the two `FUTURE_FEATURES` tables (`admission.rs:21`,
   `symtable.rs:533`).

#### Lexical scope cost (HF-981, 2026-12-27)

One insertion-ordered map per block holds the flags, count, scope and
resolved access for each `LocalSymbol`. A hidden class-comprehension name
retains access for its original occurrences. Detached annotations can
have a declaration without a resolved scope. Spelling projections borrow
the owning table. CPython's `Python/symtable.c` (PSF license) supplies the
scope rules and the locked `indexmap` crate (MIT or Apache-2.0) preserves
declaration order.

The enclosing environment has a slot per symbol and an undo log. Each
child sees exactly its ancestors' changes. A class can shadow a type
parameter while leaving an enclosing variable visible to a method, so
the two facts change independently. Returning restores only changed
slots. This removes the product of parent width and sibling count from
environment construction. Propagating actual free names, sorting new
closure slots and producing spelling projections still cost work.

On macOS arm64 against `bd5395f276`, five interleaved `release-fast`
processes per arm after one warmup gave the following wall medians.
`module_names_dump` includes parsing, scope analysis and output. The
688 non-test files in the pinned 3.15.2 library went from 338 to 256 ms.
The 3,598 differential sources went from 387 to 287 ms. Both output
streams matched byte for byte. On a fresh-store `molt-backend --image`
request for a local helper, binding went from 3.21 to 2.99 ms while
total wall stayed at 201 ms. Object emission dominates this small case.
These measurements leave installed CLI, edit and SQLGlot goals open.

The [syntax comparisons](../../tests/test_molt_discovery_syntax.py) build
only the features their examples need. `scopes_dump` reads the backend's
production `NameOperation` decision without emitting code. The default
build pulled in Cranelift and the native backend. Its Cargo invocation
timed out at 300 s on Linux. On macOS arm64, omitting default features
reduced the backend dependency graph from 212 distinct package names to
120. Both builds produced the same 36,133,968 bytes over 4,857 sources.
Keep the release-fast profile, source corpus and time limit fixed.

#### Syntax storage and traversal (HF-981, 2026-12-27)

Keep the tree's dense node arena and 32-bit child IDs. Store completed
child lists as boxed slices. A growable list in a wide enum variant
charges its capacity field to every node. Fixed lengths preserve direct
indexing and avoid adding an indirection to the node itself. Building
an initially unsized list can still require a final resize. The child
arrays and nonempty strings still own separate allocations.

On macOS arm64 with Rust 1.100, the node stride fell from 144 to 104
bytes. The pinned 688 library files contain 842,458 nodes, saving
32.1 MiB of aggregate node payload. Peak resident memory depends on
which trees are live together. On the 419-module `functools` request,
the median peak reported by the backend fell from 733 to 695 MiB
after the lexical changes. Both versions refused the same 649 imports.

Readers borrow the lists, including control-flow construction. The
private-name visitor borrows a node exclusively while visiting its
children and restores it in place. Annotation rewriting reuses its work
stack. Across the 4,286 library and differential sources, all 1,860,999
canonical nodes, positions, parents, definition names and import bindings
matched the earlier projection. Median cumulative canonicalization fell
from 113 to 36 ms across five runs per version after warmup, excluding
parsing, symbol collection and output.

#### Three kinds of spelled site

| Kind | Sites at `4a151d4447` | Answer |
|---|---|---|
| Builtin callee or accessor | 17 lines and 3 tables: `globals` (`cfg.rs:1630`), `super` (`scope.rs:502`, `transfer/mod.rs:1129`, `symtable.rs:1695`), `namespace_summary.rs` 1602, 1610, 2856–2900, `CANDIDATE_CALLS`, `CONSTRUCTORS`, `EXACT_SETS`, `operations.rs:1152` | `Resolved::Builtin`; arms match identity constants; `CONSTRUCTORS` and `EXACT_SETS` become the columns `keeps_members` and `exact_set` |
| Member of a builtin type | about 45 lines and 4 tables: `cfg.rs` 1569, 1617; `call_shapes.rs` 114, 461, 467, 472, 601, 602; `values.rs:930`; `builtin_shapes.rs` 579, 1126–1570, 1405; `truth.rs:1082`; `namespace_summary.rs` 1696, 2054, 2590, 2713, 2756–2823, 3223, 3233; `expressions.rs:822`; `HOOK_`, `GLOBALS_`, `CODE_` and `CODE_YIELDING_ATTRIBUTES` | `MemberRow[class][symbol]`, read after the receiver's class is proven |
| Name the language fixes | about 25 lines and 2 tables: `__future__`, `__all__`, `__name__`, `__package__`, `__spec__`, `__path__`, `__class__`, `__classdict__`, `self` (CPython's compiler compares it for `__static_attributes__`), `braces`, `IMPLICIT_MODULE_NAMES`, `_intrinsics` | One generated `sym::` constant each, compared as `Symbol == Symbol` |

The `__classdictcell__` search at `module_initializer.rs:1935` is in that
file's test module; it moves to the same constant when the test is next
touched. Eight comparison lines are not identifiers. They become enums at their parse
boundary, as a separate item owned by this design: the Unicode category
`"Cn"` (`admission.rs:124`), `"win32"` (`call_shapes.rs:563`), the target
and output kinds `"native"`, `"object"` and `"archive"`
(`cli_args/parse.rs:276`, `native_artifact.rs:55–56`), and the object
formats `"macho"` and `"elf"` (`native_artifact_facts.rs:190–222`).

The dunder filter at `owner_scans/corpus.rs:569` stands for "the runtime
reads this member implicitly as a protocol slot". Its typed source is the
`is_slot` column of `MemberRow`.

#### One class catalog

`ClassRow[class_id]` holds the class facts, and `MemberRow[class_id][symbol]`
holds the member facts. Member columns: `effect` (`Observes`,
`Writes(scope)`, `Binds`; `builtin_method_effect` today), `shape_transfer`
(a closed enum: `Append`, `Insert`, `Extend`, `Remove`, `Pop`, `Clear`,
`Reverse`, `Count`, `Index`, `Keys`, `Split`, `Strip`, `Find`, `Replace`,
`Join` and the rest), the signature with keyword parameter symbols,
`reflects` (exposes globals, code or a namespace) and `is_slot`.
`builtin_shapes` keeps one transfer function per `shape_transfer` variant.
Those functions are semantics keyed by a typed enum, not by spelling.

The constructor plan is one mechanism for every class. A call whose callee
resolves to class `C` reads `ClassRow[C].constructor`: the `__new__` and
`__init__` entries, the signature and the result layout. It binds when the
row has both entries as proven code addresses or runtime functions,
`physical_arguments` places the arguments, and the metaclass column says
`type.__call__` is not replaced. Otherwise it records a typed `BindDecline`.
No class name selects a row or a first slice. A row with an unproven entry
is the partial form: the same mechanism with fewer sources wired.

Rows come from two sources into one table:

- Builtin classes: `tools/gen_python_identity_catalog.py`, from
  `python_identity_catalog.toml`, `manifest.pyi` (the runtime's entries) and
  `runtime_abi.toml`. It replaces the hand-written
  `BUILTIN_CLASS_SIGNATURES` (one row, `range`) and the class list in
  `native_constructors.rs::owns_constructor_descriptors`, which the
  generator emits from the same rows. Adding a builtin class is a catalog
  row, with no code change.
- User classes: the class lane's sealed layout fills `ClassRow` for user
  class ids. This design builds no user-class producer. The Python front
  end's `ConstructorPlan | ConstructorRefusal` (`class_model.py`) is the
  contract to distil; its refusals become `BindDecline` variants.

The row types live in `runtime/molt-python-identity/src/class_catalog.rs`,
a file the class lane does not edit.

Uses in the argparse program at `b4f4ce9ab8`, over 1,007 loads of 50 names
with no catalog row: callee 515 (exception classes 197, `int` 69, `bool` 45,
`type` 45, `str` 33, `list` 26, `super` 20, `dict` 19, `tuple` 18, `float`
12, `set` 10, `bytes` 9, other 12); `isinstance` or `issubclass` argument
158; tuple member in a type test or `except` 76; alias as decorator or base
73; returned 33; other 152. The constructor plan serves the 515 calls. The
234 type-test and `except` uses need only the class identity.

#### Two-year view

- Extension types: a source-built extension's `PyType_Spec` slots fill the
  same `ClassRow`, with C function addresses as entries.
- A second Python version: catalog rows carry a version mask. The
  generator emits one table per target minor, chosen once at admission
  (`TargetMinor`).
- User classes, builtin classes and extension types share one row type and
  one binder.

#### Compile cost (owner: "1000x")

- A dynamic lookup miss also probes the shared catalog. During graph
  construction a matching lexical identifier requires interning only on
  first graph use. Absent sites, changed canonical spellings and explicit
  dictionary keys enter by spelling. Storage still follows the lexical
  site. On the 4,286-source run this reduced graph interner calls from
  923,006 to 155,332, preserving all 155,318 admitted names in order and
  the complete sequence of blocks and events.
- The build interns each distinct dynamic spelling once per module.
  Subsequent uses resolve by the catalog identity or one array load.
- Per name or attribute node: one 8-byte `Resolved`, written once.
- Per call site: one load from `resolution`, one index into `ClassRow` or
  `MemberRow`, and one `physical_arguments` check. No string hash and no
  scope walk; `builtin_at` walks the scope chain on every query today.
- Per module: one linear resolution pass. The pre-seeded symbols are a
  static table.
- Unchanged rebuild: `Resolved` and the plans are pure functions of the
  module tree and its registry row's certificate. Both already feed the
  module's lowering digest, so a stored result for that digest skips the
  whole computation. A catalog change changes the compiler fingerprint.

Cold and warm processes. The per-site savings and the per-module pass hold
in a cold one-shot run: they remove work and add no state. The skip of an
unchanged module needs a store of results keyed by the module digest. The
daemon keeps its resident function bodies in memory, and a daemon lease
ships only the bodies the daemon lacks. The one-shot route, which Windows
always takes, ships every body and starts a new process. I have not
verified an on-disk store for front-half results on that route. If there
is none, Windows repeats the linear resolution pass for every module on
every build, but pays no per-site string work. Windows takes the one-shot
route because the CLI enables the daemon only for `os.name == "posix"`
(`backend_daemon_config.py:10`) and the server uses
`std::os::unix::net`. No design records a reason.

#### Slices

Each slice is one commit with the eight-program table.

1. `LocalSymbol` and `Symbol`, the relocation, generated `sym::`
   constants in place of `DemandProtocol`, and the `tree_intern` and
   `build_join` counters. Kind 3 sites migrate. No behaviour change.
2. Soundness: the `Resolved` table, `BuiltinCandidate` and `certify`. Kind 1 sites and
   `string_set` migrate. `builtin_at`, `module_binds` and the string
   resolvers in `scope.rs` are deleted. Acceptance: `certify` is the only
   constructor of `CertifiedBuiltin`. The `string_set` producer probe is
   the one test.
3. `MemberRow`. Kind 2 sites migrate; `builtin_method_effect` becomes an
   array.
4. `ClassRow.constructor` for builtin classes from the generator.
   `BUILTIN_CLASS_SIGNATURES` and the hand list in `native_constructors.rs`
   are deleted. The binder reads `ClassRow`.
5. User-class rows come from the class lane into the same table.

#### Alternatives rejected

- Keep strings and add a lint against new comparisons. A lint polices what
  is left; the type makes the wrong form unwritable. A lint also cannot
  tell a builtin callee from a shadowing local: that needs the resolution.
- One resolver per analysis, as today. Each analysis repeats the scope walk
  and each can disagree with the certificate; `string_set` did. One table
  written once removes the disagreement and the repeated cost.
- Intern only at the analyses that compare. That leaves `Box<str>` in the
  tree and a string hash at every query site.

### One release writer: reference custody as a state machine

Owner, 2026-12-17: "Sounds like a lot of implicit state machines over the
past 72 hours." A reference's custody is a lifecycle, and today the
presence of an op encodes it. This section names the states, gives the one
transition function, and makes a second release writer unwritable. The
rule is "Implicit state machines" (HF-1030) in
`docs/design/foundation/typed_identity_state_machines.md`.

#### The defect class

HF-492: a `for` loop whose body always breaks released its iterator at the
first `next()`. The unreachable back edge left that step as the last SSA
use, and drop insertion releases at the last use. The fix added a second
writer. Today one iterator reference has three actors:

| Path | Actor | What it does |
| --- | --- | --- |
| Normal loop exit | front end, `_emit_iter_loop` | emits `DEC_REF` after the exit |
| Exceptional exit | drop insertion, exception landings | releases the owned root |
| Fused generator | `generator_fusion` | deletes the front end's `DEC_REF` (`exit_release` role) |

Drop insertion keeps its own last-use release out of the way only because
rail 3 treats any pre-existing `DecRef` as path-authoritative. The custody
state lives in whether an op exists. A Rust front end that lowers `for`
would have to port the `DEC_REF`, which is porting, not distilling.

The iterator is one client. The census of release writers on
`hf1306-tip` (`e3e3840860`):

| Writer | Sites | CPython event it stands for |
| --- | ---: | --- |
| front end `_emit_drop_owned_value` | 7 | `for` iterator pop (END_FOR/POP_TOP), scope-exit unbind, rebinding a cell or local (STORE_FAST), awaiter pop in an async generator |
| drop insertion | 1 pass | last use, Python boundaries, exception landings |
| `native_iterator/credit.rs` | 1 | normal-side end of a native iterator credit |

Every other TIR `DecRef` construction is in a test module.

#### States and the one transition function

A reference that some value holds is in exactly one state:

```rust
enum Custody {
    /// An SSA temporary: released at its last use.
    Temporary,
    /// CPython holds it on the value stack across a region: a `for`
    /// iterator (GET_ITER), a `with` manager's exit (BEFORE_WITH), an
    /// `async for` iterator (GET_AITER), a `yield from` subject (SEND).
    Stack(RegionId),
    /// A Python name holds it: released when the name is rebound, deleted
    /// or its scope ends.
    Bound(BindingId),
    /// A frame slot owns it (a generator expression's `.0`).
    Frame(SlotId),
    /// Ownership moved into an operand that adopts it.
    Transferred,
    /// The object never materializes (a fused generator's iterator).
    Dissolved,
    Released,
}
```

`Custody` is a column that `ownership_lattice_min` fills for each alias
root, beside `DropEligibility`. The producers set the first state: the
front end marks a stack value's region and a name's binding; it emits no
release. The one transition to `Released` is drop insertion's
`release(root, exit)`, called once for each exit of the state's boundary:

| From | Boundary | Exits drop insertion releases on |
| --- | --- | --- |
| `Temporary` | the last use | after the use, or on the arc where it dies |
| `Stack(r)` | region `r` | every arc that leaves `r`: exhaustion, `break`, `return`, and each exception landing |
| `Bound(b)` | the binding's live range | rebind, `del`, scope exit, exception landings |
| `Frame(s)` | the frame | the frame's own teardown |
| `Transferred`, `Dissolved` | none | never |

Other passes own the other transitions. `generator_fusion` moves
`Stack(r)` to `Dissolved` when it elides the frame. A call that adopts an
operand moves it to `Transferred` (`transfers.rs`). Neither pass deletes
or writes a release; drop insertion reads the final state.

This also fixes the HF-492 shape by construction. `Stack(r)` makes the
region's exits, not the last SSA use, the release points, so an
unreachable back edge changes nothing.

#### CPython's release points

Finalizer order is observable, so "every exit of the boundary" must equal
CPython's order, not only release once. CPython 3.15 releases at these
points (`Python/compile.c` `unwind_fblock`, `Python/ceval.c` unwinding):

| State | Event | CPython releases |
| --- | --- | --- |
| `Stack(for)` | exhaustion | at `FOR_ITER`'s exhaustion jump, before the `else` clause and the next statement |
| `Stack(for)` | `break` | at the break, after every `finally` inside the loop body and before any `finally` outside it |
| `Stack(for)` | `return` in the body | the same unwind order as `break`, then the return value leaves |
| `Stack(for)` | exception | on entry to the first handler outside the loop, before the handler body; with no handler in the frame, when the frame unwinds, before the caller sees the exception |
| `Bound(b)` | rebind | after the new value is stored (`STORE_FAST` drops the old one second) |
| `Bound(b)` | `del` | at `DELETE_FAST` |
| `Bound(b)` | scope end | at frame clear, in `co_varnames` order, after the return value is computed |
| `Bound(b)` | exception leaving the frame | not at the raise: the traceback keeps the frame and its locals until the traceback dies |
| `Frame(s)` | the generator ends | when the generator frame finishes or the generator object dies |

The last `Bound` row and the last `Stack` row differ: an exception
releases a stack value at unwind but keeps a local alive through the
traceback. The `raising-body-iterator` case of
`for_loop_iterator_custody.py` holds the stack half.

Molt may release earlier or later than this only where nothing can see
it. The proof is the `FinalizerSensitive` closure in
`ownership_lattice_min`. It must cover every object that has a `__del__`,
every target of a `weakref.ref`, `weakref.finalize` or `WeakValue*`
container in the closed world, every generator or coroutine (closing runs
`finally`), and every container that owns one of these. A root outside
that closure has no finalizer and no weak observer, so its release time
changes memory, not output. Slice 1 checks the weakref and generator
members of the closure; a missing member is a defect in the closure, not
a licence to move a release.

#### The type is the proof

- The wire. `DEC_REF` leaves the producer op set in `op_kinds.toml`, so
  the serde `SimpleIR` decoder refuses it. No front end, Python or Rust,
  can write a release. The front end writes custody instead: a region
  marker it already has (`LOOP_START` to the exits) and the binding facts
  drop insertion already reads.
- TIR. `TirOp::new` takes a generated `CreatableOpCode` that excludes
  `DecRef`. The only constructor of a release is
  `TirOp::release(root, ReleaseAuthority)`, and `ReleaseAuthority` has a
  private field in `drop_insertion`. A second writer does not compile.
  Tests get a `#[cfg(test)]` authority.
- Post-drop passes (`refcount_elim`) may remove a retain and release pair;
  they never create a release.

No verifier rule or lint polices a second writer; the program that would
need one does not type-check.

#### Check: judge and lattice

`ownership_lattice_min` states the static claim: every `Stack(r)` root has
exactly one release on each exit of `r` and none inside it. The judge
confirms it dynamically: it replays final TIR with each release as a host
`Py_DECREF`, so finalizers run in Molt's order, and compares the event
trace with CPython 3.15.2. The judge does not model `DecRef` today
(`semantics/reference.rs` has no release arm). Its owner adds that arm;
this design needs it and does not edit that file.

The witnesses are the existing ones: `builtin_shape_lifetimes`
(`["before-break", "published-released", "after-loop"]`) and
`for_loop_iterator_custody.py`.

#### Bounded experiment before the slices

Remove only the front end's loop-exit `DEC_REF` and run the HF-492
witnesses on native. The prediction: they fail with the HF-492 order. That
shows drop insertion alone has no stack custody yet. A pass would show
that some other fact already holds the iterator, and slice 2 would shrink.

Result, 2026-12-17, `hf1306-tip` at `b152b9421d`, macOS arm64, native,
dev profile. Without the edit, both witnesses pass. With it:

| Case | Without the front-end release |
| --- | --- |
| `builtin_shape_lifetimes` line 355 | fails: the HF-492 order |
| module-temporary iterator, breaking | fails: `released` before `before-break` |
| function-temporary iterator, breaking | matches CPython |
| raising body | matches CPython |
| the other six cases | match CPython |

Only module code lost the iterator. In a function, a finalizer-sensitive
iterator already reaches the loop exit through another fact, probably the
`FinalizerSensitive` boundary extension. Slice 2 starts by naming that
fact. If it is the boundary extension, `Stack(r)` reuses its placement
and adds the region boundary for module code and for roots outside the
closure.

#### Slices

1. `Custody` column in `ownership_lattice_min`, filled from today's facts.
   No placement change. Acceptance: every root gets one state, and the
   census table above is reproduced from the column.
2. `Stack(r)` placement in drop insertion for the `for` iterator. The
   front end stops emitting its `DEC_REF`; `generator_fusion` sets
   `Dissolved` and drops its `exit_release` role. The judge gains its
   `DecRef` arm: it replays a release as the host decrement. Acceptance:
   - both witnesses and one program per custody state match CPython, on
     native and in the judge's finalizer trace;
   - `range_devirt` runs before drop insertion, so with no front-end
     release it no longer declines with
     `Step(IteratorShared(Op(DecRef)))`. Report the number of argparse
     closure loops the counted-loop recognizer accepts, before and after;
   - `bench_sum`'s loop over a proven range at the C bar: instructions
     per iteration before and after;
   - the eight-program table.
3. The other six front-end writers move to `Bound` or `Stack` facts, and
   `native_iterator/credit.rs` states a normal-only `Temporary` owner.
4. `DEC_REF` leaves the wire set; `CreatableOpCode` and `ReleaseAuthority`
   land. The second writer is now unwritable.
5. The Rust front end lowers `for` with a region marker and no release.

Design B's slices touch `molt-discovery` (the interner, `scope.rs`, the
class table). Design C's touch `molt-passes`, `molt-ir` and the Rust front
end. The Python front end is frozen: no slice adds a line there. No file is
in both, so the two interleave.

#### Alternatives rejected

- Keep the front-end `DEC_REF` and port it to the Rust front end. Two
  writers stay, and every new region construct needs another hand
  release.
- Make the loop exit a synthetic "use" of the iterator. Liveness would
  hold it, but a use that reads nothing is the same implicit state in a
  different op.
- A verifier rule that rejects two releases of one root. It polices the
  defect after the fact; the type prevents it.

## Text that a call evaluates (HF-1408, slice 1 built)

Owner: w6. A fresh critic read this section on 2026-12-24: sound with ten named edits. They are in the text below.

**Answer.** The build computes the text with a small pure evaluator in Rust, compiles it, and lists it at its call site. At run time the
site compares the whole text. A hit runs the compiled body. A miss raises `NotImplementedError`. The evaluator is not trusted: if it is wrong,
the program refuses. It cannot run a wrong body.

**Why not the earlier shape.** Five pages kept the run-time compare, and the critics accepted it. They refused the producer each time.

| Page | What it got wrong |
| --- | --- |
| v1 to v3: record library imports with CPython | The texts of a user's call are not in the record |
| A compiled child runs the library (an earlier form, not landed) | It accepts a text on one call path only. The owner's rule is by site. It needs a build and a link for each text |
| The prebuilt WASM evaluator | It needs a WASM engine in a native build. Its traps are a list of imports |
| v4: an observed text at its site | No traps, no limits, no user calls |
| v5: v4 with traps and a target child | A Linux host cannot run a Darwin child. The first child needs the text that it must produce. No system mechanism traps the clock |

The common fault is an executor. An executor has a host, effects and a target. This page has none.

### The object

A text has two sources, and `s` is the call of `eval` or `exec`.

1. **A literal at `s`.** `exec("def f(): ...", ns)` holds its text. The build compiles it and evaluates nothing. `s` can be in any module, also a user's.
2. **A computed text.** `s` is in the pinned library.

For the second, let `f` be the function that holds it. The text at `s` is `T(a, m)`: `a` is the
arguments of `f`, and `m` is the state of the modules. `T` is a constant of the program at one call of `f` if each path that reaches `s` builds it from
constant arguments and the literals of `f`. The build holds a finite set `E(s)` of texts.

- **Safety holds for every `E(s)`.** A text in `E(s)` runs its own body. Any other text raises. So `E(s)` needs no proof, only its bodies do.
- **Coverage depends on `E(s)`.** A missing text is a refusal that the build can name.

So a *possible* callee is enough. `f = namedtuple; f("P", "x y")` works if discovery lists `namedtuple` as one callee among several.

### The evaluator

- **Input.** One function body from the pinned library capture, and arguments that are constants or displays of constants (`"x y"`, `["x", "y"]`, `("x",)`).
  A body from a user module or a package is never input. A user module gives literals only. The capture decides this, not a name: a source has the origin `PinnedLibrary`
  when its root is the pinned library, whose files are admitted by digest (`SourceOrigin` on `UnitEntry`). Every other source has the origin `Program`.
- **One algebra.** `Results::expression` (`molt-discovery/src/facts/truth.rs`) already folds expressions over this tree, and `value.rs` owns the scalars. The new part is a
  walker over statements that answers its `FactLookup` for names and calls. There is no second fold.
- **One owner of string operations.** The kernels of `replace`, whitespace `split` and `isidentifier` are pure functions in `molt-obj-model`, beside the Unicode tables of the target. Both the
  evaluator and the runtime call them, so build and run cannot disagree. This crate survives the switch. `join` and `startswith` are plain byte copies and compares. `%` is not moved
  yet: the runtime's formatter works on objects. Until then a text made with `%` is unknown.
- **Assumption.** An import alias and a builtin hold their initial value: `_sys.intern` is `sys.intern`, and `len` is `len`. A module can break this. Then the text differs, and the site refuses.
- **Effects.** None can be written. A read of a mutable global, a class, a file, the clock, the environment, an address or the order of a set is *unknown*. So
  no trap is needed, and the answer is the same on each host.
- **An unknown test** follows both arms. An arm that always raises is dropped, because no text comes after it. This answers `_iskeyword(name)`, whose value
  belongs to the initializer of `keyword`. A `try` follows its body and each handler.
- **A call it does not know** gives *unknown* and empties each list or dict that it receives. A native whose effect row says "reads only" does not empty them.
  These calls have a rule, and no other call does: `str`, `len`, `list`, `tuple`, `map` over `str` or `sys.intern`, `sys.intern`, `isinstance`, `type`, `enumerate`, and the string operations above. `reversed`,
  `zip`, `dict`, `set` and `sorted` read their arguments and give *unknown*. "Reads only" is a column of this one table in the evaluator. HF-1445 owns the effects of all natives, and the
  column goes when that table exists. The rules are typed ids. None names a library function.
- **Limits.** 50,000 steps, 256 paths and 8 texts for each call. All paths of a call share the steps: each statement, each expression and each element that a construct visits is one, and so are 64 bytes of a text, paid before the text is made. Over a limit the call gives no text, and the build says so. `rename=True` doubts every field: three fields give 8 texts, four
  give 16 and refuse.
- **Admission is a fixed analysis.** It runs in discovery. No backend, profile or optimization level changes it.

**Measured.** I wrote this evaluator as a scratch program and compared it with the texts that CPython 3.15.2 evaluated. That is the census below.

### The census

CPython 3.15.2, macOS arm64, `-I -S -B`: 702 library modules, top level and inside packages, each imported in a process of its own. 687 import. 313 evaluate a
text: 3,189 calls, **336 texts**, six sites. `antigravity`, `this`, `idlelib`, `turtledemo`, tests and `__main__` files are left out. HF-1408 states 329 texts for 296 modules. I cannot
repeat that count, because its module list was not kept. The same census on Linux gave 337 texts for 704 modules.

| Site | Texts | Constant arguments | Class facts, not covered | Refused | Mapping |
| --- | ---: | ---: | ---: | ---: | --- |
| `collections/__init__.py:447` | 40 | **35** | 5 | 0 | fresh |
| `multiprocessing/managers.py:978` | 70 | **70** | 0 | 0 | fresh |
| `multiprocessing/sharedctypes.py:158` | 2 | **2** | 0 | 0 | fresh |
| `dataclasses.py:499` | 50 | 0 | 50 | 0 | a module's globals, own locals |
| `turtle.py:268` | 60 | 0 | 0 | 60 | fresh |
| `turtle.py:4080` | 114 | 0 | 0 | 114 | a module's globals |
| **Sum** | **336** | **107** | **55** | **174** | |

- **Constant arguments: the evaluator gave all 107, and each equals CPython's.** It gave one more, from a call that does not run at import.
- They complete 188 of the 313 modules, and 74 of the 88 at the top level. `functools` (1 text), `typing` (1), `pickle` (1) and `traceback` (3) are complete.
- **Class facts** are the field names of a class body: `NamedTuple` (4), `inspect.py:1649` (1) and dataclasses (50). **This design does not cover them.** Dataclasses have their own row (HF-1479) and get
  their own design. The walker does not grow objects or methods for them.
- **`turtle`:** `:268` reads the signatures of live methods. `:4080` stores into its module. One rule refuses the second: the mapping is a module's namespace.
- `eval` inside a function that no constant call reaches (`inspect.py:2204`, `annotationlib.py:222`) has an empty `E(s)`. It refuses.

### Identity

- **Exactly that text:** the object's type is `str`, not a subclass, and its code points are equal in order and number. Surrogates count. No normalisation, no line-end change,
  no strip. A digest may choose a candidate and never decides.
- **The site:** the owning module's source digest, the code object that holds the call, and the start and end of the call. The runtime takes both from the caller's frame. A copy of
  the call for `finally`, or in a spliced body, has the same position and reads the same table. A frame without a position has no site and refuses, and so does a call from native code, such as `map(eval, xs)`. The first
  code step proves the position on each backend.
- **The table.** One dict for each interpreter. The key is the caller's `co_filename`, the four numbers of the call's position, `eval` or `exec`, and the text. The dict compares the whole text.
  The value is a code object, not a function, so each run makes a function over the globals of its call. The bootstrap installs the table before the application runs. A program with no text has no table.
- **The body:** site, `eval` or `exec`, inherited `__future__` flags, optimization, Python release, target and text. It names no program, so `"x y"` compiles once and programs share it.
  The table from a site to its texts belongs to the program.

### The body and the mapping

The compiled body is open. It assumes nothing about the mapping, and it takes the mapping as a parameter.

- A global is read by name from the live mapping, then from the builtins that the function captured when it was made. No static cell, no slot, no bound builtin. The runtime
  has this read: `molt_module_get_global` uses the globals of the active frame.
- So `ns = {"len": lambda x: 7}; exec("def f(): return len(())", ns); ns["f"]()` gives 7. With an empty `__builtins__`, `len` raises `NameError`. A later `ns["t"] = g` is seen.
- `eval` parses an expression after leading blanks. `exec` parses a suite. `co_filename` is `<string>`, the first line is 1, the name is `<lambda>`, and `__module__` is the
  mapping's `__name__`, or `None` without one. A missing `__builtins__` is inserted. Each run makes new functions.
- **Slice 1 admits** explicit globals in an exact dict, no locals and no closure. The dict must not be a module's namespace. The runtime marks these when it makes them
  (`alloc_namespace_dict`), so the test is one load. A subclass of `dict` refuses, because its own methods can answer a read. HF-1296 is an open edge: a loader can run a module on a dict without the mark.
- **The body owns no source constant.** A tuple of constants in a text is built at each use. CPython builds it once, so the identity of such a tuple differs. It is an open difference.
- **Three things in a text are still a miss:** a `__future__` flag that the calling module gives, an `eval` or `exec` inside the text, and `from m import *`.
- **A miss has a closed Rust type at each of its three deciders.** `MissCause`: discovery has no text for the call. `TextRefusal`: the compiler has no body for a text. `TextMiss`: the
  running program refuses, and this gives the message of `NotImplementedError`. The three know different facts, so one enum for all would hold cases that its reader can never see. A build miss holds the span of the call.
- **The site report** has one row for each site in the reached modules: the texts themselves, then each miss with its cause. A site is a call of `eval` or `exec`, or another read of one that the source
  spells: an alias, an argument, `builtins.exec`, or `from builtins import exec`. A place that may give the builtin, and that nothing proves otherwise, has a row with the cause `Unproven`: a name that the module also binds, `exec` read from another owner, and the literal name in a call or a subscript, as in `getattr(builtins, "exec")`. A variable of a function has no row. A name that a program computes, as in `getattr(builtins, "ex" + "ec")`, is not in the report, and it refuses at run time. The same is true of three spellings: the literal kept in a variable, a loop or a container (`n = "exec"; getattr(builtins, n)`), the literal as a keyword argument, and `from other import exec` inside a function. The compiler writes the
  rows to its log as `MOLT_BACKEND: text ...` when it seals a program. The daemon keeps that log. A compiler that runs without the daemon loses it. The Python driver also puts the rows in
  `closed_world_binding_fallbacks`, only when build diagnostics are on.
- **Open gap (HF-1408 item 5):** a text that is not valid Python must raise `SyntaxError`, as in CPython. Today it gets no body, so it is a miss and raises `NotImplementedError`. The fix waits for the target's own parser (HF-1416).

### The image route

`image_program/texts.rs` compiles the texts of every module in the image and installs one table. A text is a literal at the call, or
the evaluator's answer for a library function. `Solver::text_callers` gives the live calls that can run such a function, from the
settled callee sets. The texts are in the reuse key of the image. The solve does not read texts, so a text gets a body only if the registry rows answer each of its imports: a module that
only a text imports is a miss, not a false `ModuleNotFoundError`. The image report lists each miss as `text_misses`.

### What the solver must know

- **A source kind:** `Source = Module(ModuleId) | Text(TextId)`. A text has no module name, no module slot, no import entry and no initializer row. An invented name cannot be written.
- **Reach:** the call of `f` with constant arguments adds texts to `E(s)`. If the body of `f` is live, so is each text in `E(s)`. The solve only adds. A text can import, call or
  evaluate, so the loop runs until nothing is new.
- **Entry state:** every global and every builtin of a text is unknown. Unwritten does not mean absent. This is the wrong answer that the third critic found.
- **Result:** unknown, as today. The functions that the text makes are held from the start.
- **Writes:** a text gives the same write rows as a module source. A store to its own globals reaches no module. The solver never learns a fact from the evaluator.
- **Premises.** `_tuple_new(_cls, (x, y))` calls an unknown value. The result of `eval` is unknown today too, so I expect no new loss. This is not proved, and it is the number below.

### Options

| | A. Run the library: record, child, WASM | **B. Pure evaluator in discovery** | C. Build-time image heap |
| --- | --- | --- | --- |
| User `namedtuple("P", "x y")` | A child for each build | Yes | Runs user code |
| Traps, target, host | Open in each page | None needed | Eight open conditions |
| Texts of 336 | 336 recorded, with no user call | 107 | Not known |
| A producer fault gives | A refusal | A refusal | A wrong program |
| Kept after the switch | No | Yes | Yes |

**I choose B.** C can later give the evaluator module state. The critic named three more. The judge over TIR before bind is one semantics and the possible successor; today it refuses an unknown, has no
mutable list and runs after the seal. Constant propagation in the solver needs list state and must not depend on work order. Texts stored by argument miss user calls. A fourth option, one text with holes for the names, is outside the owner's limits.

### First slice

The code object that holds the site is a fact of the capture, so slice 1 has no name of a function in it. `namedtuple` is its acceptance. `managers` and `sharedctypes` make their texts with `%` and follow when that kernel is shared.

| Step | Stage of [the switch](#the-switch-adopted-2026-12-23) | After the switch |
| --- | --- | --- |
| 1. The evaluator over the canonical tree. **Built** (`closed_world/evaluated_text.rs`, `facts/text.rs`), without `%` | 1, bodies | Stays |
| 2. The open body and the two parse modes. **Built** (`source_bodies/module_initializer/text.rs`) | 1, bodies | Stays |
| 3. `eval`, `exec`, the table and the typed refusal in the runtime. **Built: the refusal** (`builtins/functions/text_calls.rs`). **Built: the table** | Runtime | Stays |
| 4a. `Source`, its identity, its reach and its entry state, defined once as the solver's input type. **Built** (`SourceIdentity`, `UnitEntry::PassedGlobals`) | 3, bind | Stays |
| 4b. A thin adapter from that type to today's discovery and its wire row. **Built** (`closed_world/program_texts.rs`, `admit_texts` in `owner_scans/program/filesystem.rs`) | 3, bind | **Deleted at the switch** |

**Must run,** native and WASM, equal to CPython 3.15.2: `namedtuple("P", "x y")` inside a function, with `["x", "y"]`, with one field, with none; an `lru_cache` program that prints `cache_info()`;
`import traceback`; the `len` program, whose text is a literal at the call.
**Must refuse:** `namedtuple("P", input())`; a compiled text at another site; a `str` subclass; a module's `globals()`.

**One predicted number: 0** modules lose a namespace premise in `import functools` against the same build with the site refused. The run also states how many premises the refused build holds, because
0 of 0 proves nothing. A control text, `__import__("sys").modules["math"].__dict__.update(pwn=1)`, must take the premise of `math`. One other lost premise refutes step 4, and I stop. The number of text
bodies comes from Molt's own module set, which is larger than CPython's: I count it in the refused build first and predict it before the run.

**Measured, 2026-12-24,** native ARM, release guest build, 3.15.2, this lane at `c1eac914df` (run `eaa11744`) against the base `8b1025f910` (run `90a3e100`). One digest covers the premise rows of all modules.

| Program | Modules | Closed, base | Closed, lane | Digest |
| --- | ---: | ---: | ---: | --- |
| hello | 5 | 5 | 5 | equal |
| `math` | 7 | 7 | 7 | equal |
| `math` and `exec("x = 1", {})` | 7 | 7 | 7 | equal |
| `math` and the control text | 7, then 388 | 7 | **0** | differs, as it must |
| `functools` | 388 | 0 | 0 | equal |

- The prediction holds: 0 lost. But `functools` holds 0 closed modules in the base too (first writer `_py_warnings:433`), so for `functools` it is 0 of 0. The third row is the proof: a text costs no premise.
- The control text calls `__import__`, which no text knows. So it also reaches each module that the program could import: 7 modules become 388.
- **Text count:** the 388 modules hold 32 texts for `collections:447`. 34 other sites have none. Each says why in the report.
- **Size:** hello is 11,950,272 bytes, and 11,952,832 in the base. One literal text adds 5,888 bytes to the `math` program.
- **Speed** (run `779e9f8d`, best of nine loops, two processes each):

| One iteration | Molt | CPython 3.15.2 |
| --- | ---: | ---: |
| `eval` of a literal text, a hit | 1,449 and 1,451 ns | 4,423 and 4,495 ns |
| `P(1, 2)`, `P` from `namedtuple` | 692 and 658 ns | 75 and 74 ns |
| `H(1, 2)`, the same `__new__` written by hand | 673 and 675 ns | 74 and 76 ns |

- **One kill line is crossed:** `P(1, 2)` is about 9 times slower than CPython. The text is not the cause, because `H` holds no text and costs the same. The cost belongs to
  each call of a tuple subclass (HF-1489), and stays open.
- **A hit still allocates** a string for the mode, a tuple of seven for the key, and a function. The target is one hash and one compare, with no allocation before the body runs. HF-1408 holds this.
- **Build time of a `functools` program: not decided.** The `module_graph` phase, which holds the solve, took 15.2 to 26.8 s in the lane (two runs) and 17.8 to 28.8 s in main
  `9ab9947d76` (four runs), five warm builds in each run. The lane shows no loss, but the shared guest moves more than the limit of 5 %. A count of solver work must decide it, not a clock.

**Kill lines:** more than 0 bytes in hello, 1 s of cold build or 5 % of solve time for `functools`, 5 µs for a hit in release, or `P(1, 2)` slower than CPython 3.15.2.

### Open

1. **Decided by the integrator, 2026-12-24:** step 4b may touch today's discovery, and only 4b. HF-1408 stays open after slice 1 until the owner decides otherwise.
2. **For the owner:** the words of contract 0216, section 4, and the pages that state the old rule. The answers of 2026-12-23 give the rule, and not the text.
3. **For the owner:** a literal that a program passes to its own function, as in `def run(source): exec(source, {})`. The build would have to evaluate the program's function. Today the site refuses, and the report says `ProgramFunction`.
4. **Still refused after slice 1:** fields that a program computes, `rename=True` with more than three fields, `NamedTuple` classes, and dataclasses of the library (HF-1479).
5. **Not checked:** LLVM, the JIT, x86, the census on Linux and WASM, and a real application. `typing` and `traceback` have
   other stops (`_typing`, `_sre`, HF-1350) that this page does not remove.

**End state, after the compare.** A call whose text arguments are build-time constants is specialized at build. The program then builds no text at run time, and the code that
builds the text is shaken out. The compare stays as the fallback for every other call. Slice 1 has no code for this.

**A text that is not valid Python.** It raises `NotImplementedError` today, where CPython raises `SyntaxError`. The runtime's parser cannot decide this: its grammar is older than the
targets, so it also rejects valid text (HF-1416). When that parser is the target's own, a miss is parsed after the compare, and an invalid text raises `SyntaxError`.

## A class that the library completes (HF-1479, design)

Owner: w2, 2026-12-26. Three critics read this page. Their changes are in the text.
**The contract is final:** contract 0216, "Source texts that the build compiled", at c73d88753a.

**Answer.** The build runs what the pinned library does to a class statement, in the judge, on the TIR of the library itself. At each call of `exec` it
keeps the text, compiles it, and runs on to the end of the statement. Each text becomes an ordinary compiled body. The program compares the whole text before it uses the body. The solver owns each fact about the class. Nothing here names `dataclass`.

The boxed judge (`runtime/molt-runtime/src/tir_reference.rs`) holds real objects and calls the runtime's own entry for each native operation.

### Why a data class is slow, or fails

| # | Cause | Evidence | Who removes it |
| ---: | --- | --- | --- |
| 1 | `import dataclasses` does not finish. `_ast` imports its names from `ast`, and `ast` imports `_ast` | ARM, native, 3.15.2, run d93c64c4 on 3c9cfaed72, 2026-12-23: `ImportError` for `AST` | HF-1336, on `lane/native-typing-ast-3` |
| 2 | The library calls `exec` on a text made from the fields. The globals belong to a module, and the locals are separate. The runtime refuses both, and the build has no text | Read, not run | Slices 2, 4 and 5 |
| 3 | The constructor site refuses a data class by name (`visitors/classes.py:196`), and each decorated class | `call_anatomy.md` 4.5 | The solver |
| 4 | The Rust bodies lack the class facts that the fast path needs | HF-1188. Whole programs, 2026-12-17, macOS arm64, Cranelift, lowered by Python and then by Rust: `bench_attr_access` 124.2 M to 617.5 M instructions, `bench_class_hierarchy` 5.49 G to 13.93 G | The solver |

The numbers of 2026-12-17 compare two trees of that day. Main today is not measured, and no run of a data class of the library exists, because of cause 1.

### The clients

A class statement ends with calls: `metaclass(name, bases, namespace)`, then each decorator. A client is a call that can reach a call of `exec` or `eval` whose text is not a literal. The build looks for that, and for no name.

| Client | Pinned Lib | `src/molt` | Texts of a class |
| --- | ---: | ---: | --- |
| `dataclass` | 36 | 788 | 3.12: one for each method (`dataclasses.py:473`). A plain class has 3, and a frozen ordered class has 10. From 3.13: one |
| `typing.NamedTuple`, as a base | 4 | 59 | One, through `namedtuple` |
| `Enum`, `_simple_enum`, `total_ordering`, `ABCMeta` | 56 | 126 | None. They belong to the solver alone |

I counted the sources with a parser, by name. 30 of 613 Lib files do not parse under 3.12. `src/molt` is Molt's own compiler, so 788 says nothing about applications. Before slice 5, count the shapes of "What a stand-in gets wrong" over the pinned program corpus.

### The request

The front end lowers the class statement to one TIR body, with the lowering that the program's own class body uses. The judge runs that body. No other evaluator exists: not for `field(...)`, not for an annotation, not for an option. Two substitutions come first:

- **A stand-in replaces each expression that is not library-only, and nothing around it.** `field(default=load(PATH))` keeps the call of `field` and gets one stand-in. `list[G[int]]` with a user class `G` keeps `list[...]`.
- **Each function of the class body is empty.** A library decorator on it still runs: `property`, `cached_property`, `abstractmethod`.

**When a name is known.** All five must hold. Else the name is a stand-in.

1. It has one binding in its module, and that binding comes before the class statement runs. An alias of `ClassVar` that is bound after the class is not known.
2. The binding is a constant, a library-only expression, or an import that ends in the library. The build follows an import through modules of the program while each link has one binding: `from compat import CV` works.
3. A mutable object is known only if each use of it is a read. After `KW["kw_only"] = True`, `KW` is unknown.
4. A module-level `if` on `TYPE_CHECKING` or `sys.version_info` is decided. For a `try` around an import, the judge runs the import. If it ends for the target, the first arm is decided. Else the name is unknown: `curses` is in the pinned library, and `_curses` is not on Windows.
5. A base is known only if it is a class statement with one binding, and the build sees no store into it from outside, such as `B.x = 5`.

An unknown option of the decorator, or an unknown base, ends the request with `UnknownValue`.

**What a stand-in answers.** In a type position it is a new empty class. In a value position it answers identity, `isinstance`, its class and its hash. Each other question stops the operation that asks:

- Inside an expression, that operation gives a stand-in. A failed call of the library on a stand-in does the same.
- Inside the decorator, the request ends with `UnknownValue`. The library asks for the truth of `init=`, `repr=`, `hash=`, `compare=` and `kw_only=`, so an unknown one is never guessed.
- `repr` and format give a real string with a mark in it: the digest of the request and a number. If the text at `exec` holds a mark, the request ends with `UnknownValue`.
- `MappingProxyType(metadata)` only asks for a mapping. An unknown one has no entries.

**What a stand-in gets wrong.** Each case gives a text that can differ. The program then compares, and refuses. The report names each class and the line of the code that can change it, as a row `MayDiffer`:

| The program's code | The real library | The build takes |
| --- | --- | --- |
| A default whose class has `__set_name__`, which can delete the attribute | No default | A default |
| A metaclass, a base with `__init_subclass__`, or a decorator below the library's | The changed class | The class as the statement states it |
| A default that a function of the program returns: it can be a `Field` | The options of that `Field` | A plain default |

A default whose class has `__get__` ends the request with `UnknownValue`, because the library reads it through the class. If the build cannot see the class of a default, the row is `MayDiffer`. The row goes when the solver shows that the code stores nothing in the class.

A library error before `exec`, as for `x: list = []`, needs no report. The program runs the same library code and raises the same `ValueError`.

**Annotations.** The input holds the annotation *expressions*, not their names. With `from __future__ import annotations` each one is a string. The library runs its regular expression on it and looks the name up in the module of the class, so the build makes that module object by the same rules. This path needs `re`, `_sre` (HF-1350) and `functools`. 784 of the 788 classes of `src/molt` take it.

**The module of a text is the one that the library selected in the judge.** `__module__ = "pkg"` in a class body moves the globals to `pkg`. If the judge does not hold that module, the request ends with `UnknownModule`.

**A base ends first.** A request runs the request of each user base to its end, `_add_slots` included, with its text compiled. `_add_slots` removes class attributes, so a base that stops at `exec` gives a wrong subclass.

### The judge

| # | Subject | Today | Needed |
| ---: | --- | --- | --- |
| 1 | Unknown values | Each word is a real object | A class of object whose operations stop the request or the expression |
| 2 | Before the seal | It runs a closed document | A second document that holds only the library. It seals first. No program body is in it |
| 3 | Entry | It starts at the main module and ends at exit | Run the initializers, then take requests. Each request starts from the state after the initializers |
| 4 | The call of `exec` or `eval` | The runtime refuses a text that has no body | The front end compiles the text, and the body joins the end of the function table. `Program` borrows a fixed table today |
| 5 | Where it lives | `#[cfg(test)]` in `molt-runtime`, with test hooks in `object/mod.rs`, `module_table.rs`, `frames/activation.rs` and `lifecycle.rs` | A build of the runtime with these hooks that the compiler can start. The product runtime keeps none |
| 6 | The machine, identity, the target, the budget | 1,000,000 steps and 16 nested callbacks | See below |

**The machine is one more effect in the vocabulary of HF-1445 (`runtime_abi.toml`).** An operation that touches a file, a process, the network, the environment, the clock or the random source does not run in the judge. So does an operation that can block, such as a wait on a lock, and one that starts a thread. A native with no statement counts as one that touches.

| Who reaches the operation | Result |
| --- | --- |
| An expression of the class statement, also deep inside a library function that it calls | The innermost expression of the program that holds the operation becomes a stand-in. `field(default=time.time(), init=False)` keeps `field` and `init=False` |
| The initializer of a library module, at the start or in a request | A read gives a marked value, and the initializer goes on. `logging` reads the clock at import (`time.time` on 3.12, `time.time_ns` from 3.13). If it cannot go on, the name of the module becomes a stand-in, and `ClassVar[...]` around it stays |
| The library, for its own work on the class: from the call of the decorator, the metaclass or `__set_name__` to its end | The request ends with `Machine` |

**Identity, hash and order.** The judge gives one answer to `id`, to a hash and to the order of a set, and each run of the program can give another. `id` and the default hash are a serial number, and strings hash with a fixed seed. The result carries a mark:

- a hash, an `id`, and each value computed from one;
- a sequence or a dict that a walk over a set made, or a sort by a marked key, for its order.

`len`, `in` and the set operations remove the mark of an order on the set itself and on a full copy of it. `sorted` without a key removes it for strings and numbers only, because frozensets have no total order. Every other operation makes a marked value of a marked order: `list(s)[:1]`, `enumerate(s)`, `"".join(s)`, `min(s, key=len)`, `next(iter(s))`, `s.pop()`. The library may branch on a marked value for its own work: `inspect.unwrap` keeps `id` values in a dict for each class with `slots=True`. **If a mark reaches the text, or a branch or an order inside an expression of the program, the request ends with `RunDependent`,** with one row in the report.

So `sorted(names, key=hash)` and `field(kw_only=hash("a") % 2 == 0)` refuse. `field(default=repr(object()))` stays, because the text does not hold the digits.

**What the library does with a set of the program.** `namedtuple("P", {"a", "b"})` and `make_dataclass("M", {("a", int), ("b", int)})` walk it, and the order reaches the text: `RunDependent`. `__slots__ = {"a", "b"}` in a base only answers `in`, so the texts stay equal.

**The target.** The judge answers for the target, not for its host. `field(repr=sys.maxsize > 2**32)`, built for wasm32, is False.

| Host fact | Who answers |
| --- | --- |
| Platform and version: `sys.platform`, `sys.version_info`, `sys.implementation`, `sys.byteorder`, `sys.builtin_module_names`, `os.name` | The target record of the program's own build |
| Widths: `sys.maxsize`, `sys.hash_info`, `sys.float_info`, `sys.int_info`, native sizes in `struct`, `array` and `ctypes`, the hash of a number | The same record |
| Facts of the running program: `sys.argv`, `sys.path`, `sys.executable`, `sys.flags`, the encoding, the locale, the number of processors | Nobody. They are reads of the machine |

A native that needs a host fact with no answer in the record counts as one that touches the machine. A missing row costs a text and never gives the host's answer.

**Budget.** One request has 1,000,000 steps. A native is charged by the size of its result before it runs, so `list(range(10**9))` ends as `Steps`. The memory of a child has a cap with the same cause. The result of `sum(range(10**12))` is small and the call runs for hours, so a child also has a limit on processor time, with the cause `Time`: 100 times what a full step budget takes in slice 3. **`Time` stops the build with an error that names the class.** The speed of a machine must not decide what a program does. `Steps` in an expression replaces the innermost expression, as for the machine. The initializers have a budget of their own: they need about 200,000 to 240,000 bytecodes, and one bytecode can be five steps.

**The start state** holds `re`, `dataclasses`, `typing` and `inspect`. The initializers run with no variables, no arguments, an empty `sys.path` and isolated `sys.flags`.

**One parent process runs the initializers, and each request runs in a child made by `fork`.** The build starts the parent at the first request that has no kept answer. Its input is a pipe from the build. When the build ends, the pipe closes and the parent ends. The parent has one thread. Windows has no `fork`: there each request runs the initializers.

### The cost

CPython bytecodes, `-I -S -B`, macOS arm64, 2026-12-26. TIR steps and time are not measured.

| | 3.12.16 | 3.13.18 | 3.14.10 | 3.15.2 |
| --- | ---: | ---: | ---: | ---: |
| Start state | 225,636 | 228,946 | 238,739 | 202,320 |
| One request, five string annotations | 6,975 | 7,116 | 8,139 | 11,571 |
| The same class as the second in one process | 6,919 | 7,060 | 8,078 | 4,276 |
| 100 requests | 0.70 M | 0.71 M | 0.81 M | 1.16 M |

**The library document is the largest cost, and it is not measured.**

- **Its roots** are the modules of the start state and the library modules that the class statements name. Their import closure joins them.
- **It is a set of sealed modules, not one image.** The key of each is its source digest, the target record, the Python minor and the compiler build. A new import adds a module and drops no answer.
- **No fact of another module enters a sealed module.** It reads each import, each global of another module and each builtin live. With such facts in the key, one new import would change many keys and drop the answers. The judge runs a module for a moment, so slower code costs little there.
- **The compiler builds it** at the first request with no kept answer, and keeps it in the store of its compiled modules. The owner, the bound and the end are those of that store.
- One set exists for each Python minor and each target record.

**The key of a request:** the class statement; the options; the key of each base; the import bindings and constants that it used; the `__future__` flags; the enclosing scopes; the value of `cls.__module__`; the target record; the build of the judge; the sealed library modules that it read; and each lookup that found nothing. The answer is the list of texts, or the cause. An unchanged build starts no judge. An edit of one class runs that class and its subclasses.

**A failure of C.** The judge and the program share one runtime. A defect in `dict.items` gives the same wrong text in both. The program would make that text by itself too, so C adds no wrong result. CPython is the oracle for that defect.

### The experiments

**First, the stand-in rule on CPython.** `dataclass_standin_run.py` builds each class again with stand-ins and compares the texts. It is in `logs/agents/flagship-20261206/handoff-20261208/`, SHA-256 `88267b60c063…`. Result, CPython 3.15.2, 2026-12-25: 839 classes, **838 equal, 1 different**, 0 refused. The one is `ProcessSample` in `src/molt/process_model.py`, whose defaults have a `__get__` that raises. It ends with `UnknownValue` by the rule above.
Not in that run: the machine, the marks, and the rules for a known name. 25 more classes on the four versions, with the substitutions made by hand, gave the real text on 2026-12-26.

**Second, the judge.** In the test host, take a program that imports `dataclasses` and states the 50 Lib classes, on each of the four versions. Compare the texts with CPython.

| Result | What follows |
| --- | --- |
| 50 of 50 texts equal | C is right |
| 47 to 49 | Name each cause. The integrator rules |
| Fewer than 47, or a new rule for one library function | C is refuted |
| Two orders of the requests give two texts | The restore does not work. C stops until it does |
| The cold library document and all requests cost more than the program's own cold compile, or one request more than the compile of the module that states the class | C needs another way to keep the library. The integrator rules |

The run prints the time and the size of the library document, the steps and the time of the initializers and of each request, the depth of callbacks, and each native that a request reaches.

**Prediction:** 50 of 50. None for the time.

### Slices

| Slice | Needs | Ends when |
| --- | --- | --- |
| **1. Delete the ten dead intrinsics. Built,** 2026-12-26. See "What goes" | Nothing | The Rust tests and the data class programs give what they give on main |
| **2. A literal text over the globals of a module, with locals of its own** | Nothing | The programs of that section equal CPython on the four versions, native and WASM |
| **3. The judge experiment** on the 50 Lib classes | `lane/native-typing-ast-3`, a provider of `_sre` (HF-1350), items 2 to 4 of the judge in the test host, the farm | The table above has a row |
| **4. Class statements that are library-only,** and `make_dataclass` and `namedtuple` of known arguments | 2 and 3; item 5; the native statements | A data class of the Lib equals CPython on each version |
| **5. Stand-ins, the machine, the target and the reports.** The evaluator of HF-1408 (`evaluated_text.rs`, 1,190 lines) leaves in the same landing | 4 | A data class of a program equals CPython on each version. HF-1479 closes |
| **6. The speed of a data class.** Owner: the holder of HF-1188 | 5, and the solver | The acceptance under "What the solver owns" |

Code objects from `compile` are HF-1546, after slice 5.

**The start cost stays.** The program still runs all of `_process_class` for each class: 100.5, 97.9, 99.5 and 75.8 µs on 3.12 to 3.15 of CPython. Molt's cost is not measured. No design removes it today: the sheet for a heap that the build makes was refused and shelved on 2026-12-23 (`discovery_value_flow.md`, "Sound build-time initialization").

### Slice 2: a literal text over a module's globals

**The build already compiles each literal text,** whatever its namespaces are (`ProgramTexts::extend`, `closed_world/program_texts.rs`). Then `find_text` (`text_calls.rs`) refuses it with `ModuleNamespace` or `SeparateLocals`. Those two go. Three build misses stay: `InheritedFuture` (the module of the call has the future import), `InText` (the call is inside a text), and a star import in the text. **Clients:** no file of the pinned Lib (634 parsed), `bench/`, `examples/`, `tools/` or `src/` has such a call with a literal. Seven differential programs have nine: four with locals of their own and five with no arguments. So few programs gain from this slice alone. It makes the mapping that slice 4 needs.

**The mapping,** as CPython has it on all four versions:

- A name at the top of the text is read in the locals, then the globals, then the builtins. Each binding and `del` goes to the locals. Any mapping can be the locals, so a read or a store can run code of the program. Only `KeyError` means "absent".
- **A name is global in the whole top when the symbol table marks it so in the top block** (`symtable.rs:1489`). That is a `global` at the top, a `global` in any nested scope, also one that never runs, and a walrus inside a comprehension or a generator of the top. Then its reads skip the locals, and each binding and `del` goes to the globals: `exec("K = 4\n[K := i for i in (9,)]", g, l)` never touches `l`. A plain walrus goes to the locals.
- A function, a class body and a generator read the globals and the builtins only, and a `global` name in them is a write to the globals. An inlined comprehension reads as the top does.
- With no arguments the globals are those of the calling frame, and the locals are what `locals()` gives there. In a comprehension at module or class level that is a copy.
- `locals()` in the text is the mapping itself. The functions of the text have the module as `__globals__`.
- **One body serves every call.** The top uses the lowering of a class body, `NamespaceGet` and then the globals, with the locals in the place of the class namespace. The runtime passes them as it passes the globals.

**The write fact. It must land with the runtime change: without it the program is wrong.** The site publishes its globals and its locals apart, each as `Fresh` (a dict display), `Module(M)` (`globals()`, `m.__dict__` and `vars(m)` of a known module), `Class(C)` or `Unknown`. Globals not given are `Module(M)`, in every frame: `def f(): exec("global K\nK = 3")` changes the module. Globals given without locals: the locals are the globals, also in a function and in a class body. Neither given, or `locals()`: the locals are `Module(M)` at the top of a module and `Class(C)` in a class body. In a function they are `Fresh` from 3.13. On 3.12 they are the one dict that `locals()` gives in that frame, so they are `Unknown` unless the build follows that dict. The site reads keywords too: from 3.13 `exec(text, locals=x)` is legal. A `*args` or `**kwargs` is `Unknown`. The text publishes three sets of names:

| Set | Names | Written in |
| --- | --- | --- |
| Top | Each name that the top binds or deletes and that is not global. That includes an import, `except ... as` (a store and a delete), a `match` capture, `type`, `def`, `class`, `for`, `with`, `__doc__`, and for an annotation `__annotations__` to 3.13, `__annotate__` and `__conditional_annotations__` from 3.14 | The locals |
| Global | The global names of the top and of each nested scope, and `__builtins__`, which `exec` itself inserts when it is absent | The globals |
| Own namespace | What the rule for module code gives for `globals()`, `locals()` and `vars()` in the text | Both, because that rule does not tell them apart |

- **Each write is a store or a delete, as the text states it.** A read of a field needs "the slot has a value", so a delete is a fact of its own.
- `Module(M)`: a foreign write of each name in `M`. If `M` is `builtins`, it sets `foreign_writes_builtins`.
- `Class(C)`: a write of each name in the namespace of `C`, and none in the module. `class C:` with `x = 1` and `exec("x = 2")` gives `C.x == 2`.
- `Unknown`: a foreign write of each name in every module and class, `foreign_writes_builtins`, a write of that member on every object, and a write of that key in each dict that can be the mapping. `exec("x = 'text'", {}, p.__dict__)` changes the field `x` of `p`, and `exec("K = 2", {}, d)` changes `d["K"]`.
- The text also reads both mappings by name, so no store of `M` is dead.

**Module code has the rule for a read of its own namespace, and a text uses it.** `namespace_builtin_use` and `own_namespace_use` (`namespace_summary.rs:2249` and `:3069`): a mapping that is only read writes nothing, a literal key writes that key, and a mapping that escapes writes every name. `__globals__` and `f_globals` have their rule in the same file (`:2231`). **Two rules there must change in this slice.** `module_value_use` (`:2340`) takes `sys.modules[__name__]` for the module of the code. In a text `__name__` comes from the mappings of the call: with `{}` it is `"builtins"`, so that module is `Unknown` in a text. The runtime admits such a text today; whether main gives a wrong result there is not measured. The other rule is right only because of today's refusal: `call_write_dependencies` (`:930`) says that `eval` and `exec` only read a mapping that they receive. So `exec("K = 2", globals())` gives no write row today. The call must give the rows above, and every name when the build has no text for it.

**Files.** `text_calls.rs`; `source_bodies/module_initializer/text.rs` and `class.rs`; `namespace_summary.rs`; `closed_world/program_texts.rs` and `transfer/`; `owner_scans/program/filesystem/text_bodies.rs`; the text of HF-1408 above. Nothing under `src/molt/frontend`. **Kill lines:** one lost namespace premise in a program with no such call; more than 0 bytes in hello; more than 5 % on the 1,450 ns that `eval` of a literal costs today.

**Test programs.** `eval_locals_scope`, `exec_locals_mapping`, `exec_locals_shadowing`, `exec_class_body_locals`, `exec_class_scope` and `exec_in_function_locals` in `tests/differential/basic` lose the mark of an expected failure. `exec_eval_compile_capability_errors` keeps it, because it also prints a code object of `compile`. One new program has a compiled function that reads `K` after each of these, and prints it:

- `exec("K = 2", {}, m.__dict__)`; the same through a dict that the build does not know; `exec("global K\ndel K", globals(), {})`.
- `exec("[K := i for i in range(3)]", globals(), {})`, the same with `eval`, and with a generator; `K` at the top beside such a walrus; `exec("def f():\n global K\nK = 7", globals(), {})`.
- In a function: `exec("global K\nK = 3")`, `exec("K = 2", globals())`, and `d = locals(); exec("Z = 2"); d.get("Z")`, which is 2 on 3.12 and `None` from 3.13. In a class body: `exec("J = 2", globals())`, which changes the module and not the class.
- A class with `x = 1`, then `exec("x = 2")`, `exec("del x")` and `exec("x = 2", globals(), locals())`; `exec("del x", {}, p.__dict__)`; `exec("K = 2", locals=m.__dict__)` from 3.13; `exec("import sys\nsys.modules[__name__].len = lambda x: 7", {})`, then `len(())`.
- `exec("globals()['K'] = 2", globals(), {})` and `exec("locals().update(K=2)", globals())`.
- `exec("len = lambda x: 7", vars(builtins))`, then `len(())`; `exec("x = 'text'", {}, p.__dict__)`, then `p.x`.
- `except ... as K`, `import os as K`, `type K = int`, a class body with `global K`, and `K: int = 2`, each over `globals()`; `exec("def f(): return K", globals(), ns)`; a mapping with `__missing__`; one that raises `ValueError`; `len` in the locals.

### The text of a class at its site

- **Two entry states.** The entry state of the locals is unknown. The entry state of the globals is the solved state of that module when the caller proves it, and unknown when it does not.
- **Writes.** The write set of the site is the union over its texts, because another text raises before it runs.
- **A body that uses solved globals has the module in its key.** Modules `ma` and `mb` each state a frozen `P` with `x: int`, and `mb` binds `hash`. The texts are equal. On CPython 3.15.2 the hashes are -6644214454873602895 and 7.
- **Inside one module** two classes with equal texts have one body. The body states no fact about its locals that only one class proves. Each run makes new functions with their own cells.

### A code object from `compile` (HF-1546)

`typing.get_type_hints` and `singledispatch.register` with a string annotation call `compile(text, "<string>", "eval")` and later `eval` on the code object. The runtime refuses each code object today (`NotText`). This is open work, not an exclusion.

- `compile` is a site like `exec` and `eval`: its place, its mode and the whole text are the key, and the table gives the code object. A text that the table does not have refuses there.
- `eval` or `exec` on that object runs the body over the globals and locals of *its* call. The body assumes nothing about them.
- The library changes the text first (`_rewrite_star_unpack`), so the build runs that code as a request with constant arguments.
- `exec(f.__code__)` is another question and stays open.

### Which package may run at build

Each source has an origin that the provider gives: `SourceOrigin::PinnedLibrary` or `Program` (`transfer/mod.rs`). The build may run a body only if its origin is the pinned library. One function beside the provider answers this, and the front end, the stand-in rule and the judge ask it.
A package from outside is `Program`, by contract. A decorator of `attrs` refuses with `ProgramFunction`. A standard `@dataclass` inside such a package is a class statement like one of the program.

### What refuses

Each is a case of `MissCause`, with its source range. The site raises at run time as today.

| Cause | Program |
| --- | --- |
| `ClassBody`, new | The names depend on a branch that the build cannot decide, or on `exec` in the body |
| `UnknownValue` | An option, a base or a mark that the build does not know |
| `UnknownModule`, new | `__module__` names a module that the judge does not hold |
| `NotAClassStatement`, new | `make_dataclass(...)` with arguments that a program computes, and a user function that calls `dataclass` |
| `Machine`, new | The library itself touched the machine to make the text, or reached a native with no statement |
| `RunDependent`, new | A value that can differ between two runs reached the text or decided an expression |
| `Time`, new | The limit on processor time ended. The build stops |
| `Steps` | The budget or the memory ended |

### What the solver owns

When the solver proves that no writer exists, the site has no test. This page adds no record of the finished class, no version and no guard.

| Fact at `Point(i, 2)` | From |
| --- | --- |
| The global `Point` has one writer, and the decorator returned this class | The value of `Point`: `wrap` returns `cls` |
| `__init__` is this body, with these cells and defaults | The writers of the class cell, of `__defaults__` and of each closure cell |
| The metaclass is `type`; `__new__` is `object.__new__`; no `__setattr__`; no data descriptor on a field name | Lookup in the cells of the class and its bases, and of the class of each default |
| The place of each field | The stores of `self.x` in the bodies of the texts |

**The stores of the library serve all classes, so the solver must keep the classes apart** (`computed_member_store` in `call_anatomy.md`).

| | 3.12 | 3.13 to 3.15 |
| --- | --- | --- |
| Texts of a class | One for each method. `_create_fn` returns one function | One. It returns a tuple of functions |
| Store of a method | `_set_new_attribute(cls, "__init__", fn)`, once for each method. The name is a literal at most calls, and the `setattr` is in the callee | `for name, fn in zip(self.names, fns)`, then the same callee (3.15: `:517`, `:920`). The `setattr` in the loop itself serves only `__hash__` |
| Store of a default | `setattr(cls, f.name, f.default)` in a loop over the fields | The same |
| `slots=True` | One `type(cls)(...)` call in `_add_slots` makes each second class, after the texts | The same (3.15: `:1378`) |

- **The fact: `AnsweredRequest`.** The build publishes each request that it answered: the statement or call that began it, each text site that it reached, and the text and body there. The set is closed, because the build made it. It names no library function.
- **How the solver uses it.** One answered request is one context for **every library call from its start to its end**. In that context `cls` is one class, the second class of `_add_slots` is one class, `self.names` is one list, and `fns` is the tuple of one text. So each store has a known name and a known body.
- **A statement that runs more than once,** as in a function that makes classes, gives a summary of many classes. It proves nothing about one of them.
- **It is a context and not a proof.** Where the solver cannot prove the list, the tuple or `zip` with its ordinary rules, the class stays open: slow and right.
- **Consumer: the solver. Holder: HF-1188.**
- **Experiment,** before slice 6, on 3.12 and 3.15: one data class, then 100 in one module, with and without `slots=True`. Pass: each class has its own `__init__` body at each construct site, and the solver's work for 100 is at most 100 times the work for one.

**No other speed mechanism is new.** Three designs serve a data class as they serve a class that a person wrote.

| Site | Design | Facts it needs |
| --- | --- | --- |
| Construct | `call_anatomy.md`, "Proven instance layouts through a loop" (HF-1476) | The class value, `type.__call__`, the selected `__new__` and `__init__`, the result class, the defaults, the fixed layout |
| Read | The same section | The exact class of the receiver; the offset and the representation of the field; the slot has a value; no data descriptor and no `__getattribute__` before it |
| Virtual object | `79_virtual_objects.md` (HF-682) | Construct has made the allocation and its stores visible, and the release runs no code |

Donors, not on main: `40ed6e43ed` (exact class across call edges), `2d5665aea0` (instance eligibility and C3), `8d2eea9dd2` (escape and finalizer obligations), `6de248f638` (demand along call edges). `object_layout_contract.md` (HF-1082) binds the layout.

**A frozen class needs one general rule.** Its text calls `object.__setattr__(self, "x", x)`, where `object` comes from a closure cell. Such a call with a constant name, on a receiver that is proven fresh and of a known class, is the store of that field, when the lookup finds no data descriptor or finds the slot's own. A class that a person writes in this way gets the same store.

**Acceptance of slice 6, on each Python minor.** A data class and the same class written by hand retire equal instructions for each iteration at a proven site, on LLVM and on Cranelift. Four shapes: plain, `frozen=True`, `slots=True`, and with a default. The bar for both stays the same loop in C with `clang -O2`. The loop builds and reads `Point(i, 2)`.

**The classification of the fields is the library's own (HF-962).** `_is_classvar`, `_is_initvar` and `_is_kw_only` decide it, in the judge and in the program. HF-962 closes when a program with all three forms equals CPython.

### What goes

The library file that used the 14 intrinsics of `types/dataclasses/` left with 6997c9ea0d. I searched each name in every tracked file.

**Gone with slice 1,** because no code called them: `make_dataclass`, `is_dataclass`, `fields`, `asdict`, `astuple`, `replace`, `set_field_metadata`, `eq`, `hash_fn`, `repr`, the outcomes `DataclassReplaceInitFalse` and `DataclassReplaceMissingInitVar`, and six runtime names.

| Still there | Who uses it | When it goes |
| --- | --- | --- |
| `set_init_template`, `init` | The Python front end emits both (`visitors/classes.py:1714` and `:1745`), and no library file reads the result | With those lines |
| `init_trampoline` | `init` makes a function on it (`initializer.rs:408`) | With `init` |
| `init_globals` | No program. The identity catalog has a row for it, and two binding tests read it | With that row |

These four take with them `frontend/dataclass_init.py`, `InitPlan` in `code_auxiliary.rs`, the class slot `DataclassInitTemplate` and the layout guess for data classes. The compiled text of `__init__` is the initializer, so `InitPlan` has no client. Passing tests name these four, and each such test needs its row on main first. They leave with the Python front end at the latest.

### Options

The judge over the library's TIR, by ruling. Refused: the tree evaluator of HF-1408 with objects, and recognition of the decorator, because each is a second meaning of Python; a child process that runs the compiled library, because it needs the target's machine.

### The programs

**Must run,** native and WASM, equal to CPython on 3.12 to 3.15: `dataclasses_parity.py`, `dataclass_full.py`, `dataclass_slots.py`, `dataclass_kwstar_opts.py`, a module that binds `hash` before a frozen class, `x: ClassVar[int]` and `x: InitVar[int]` with and without the future import, `field(default=time.time(), init=False)`, `log: ClassVar[logging.Logger]`, `ClassVar` through a program module, a base with `__init_subclass__`, and an identity
decorator under `@dataclass`. **Must refuse, with a named row at build:** a class body with an undecided branch, an option that a user function returns, a base with a store from outside, and `make_dataclass` over a set.

## Porting method

The Rust frontend translates an admitted syntax tree to typed TIR. The pinned
CPython compiler supplies the reference for binding, evaluation order and control
flow. Molt adds typed facts, closed-world identities and the refusals required by
[contract 0216](../spec/areas/compat/contracts/dynamic_execution_policy_contract.md).
Use the source pin for each target minor. [Source pins](../../config/cpython_regrtest_sources.toml)
· [Binding in CPython 3.15.2](https://github.com/python/cpython/blob/v3.15.2/Python/symtable.c#L628)
· [Region unwinding in CPython 3.15.2](https://github.com/python/cpython/blob/v3.15.2/Python/codegen.c#L492)

| Part | Model | Oracle |
|---|---|---|
| Binding | Resolve each name to a typed local, cell, free, explicit or implicit global, or class namespace access. Keep comprehension and annotation scopes explicit. Start from the existing Rust symbol table. | Compare each lexical scope and symbol with the selected CPython's `symtable` on its pinned `Lib` and the program corpus. Check cell ordering, implicit class cells and code-object free variables against the corresponding CPython compiled code objects. |
| Scope storage | `symtable::SymbolTable::resolve` associates each name occurrence with its lexical entry, storage, cell owner and lookup order. Inlining puts a comprehension in the host code object while keeping the comprehension’s own entry. | `test_rust_scope_storage_matches_cpython_symtable` compares the query with CPython 3.15.2 instruction positions over pinned Lib, Ruff and the differential corpus. The sibling comprehension assertion checks the CPython global-load row. The storage comparison uses the operations chosen for each occurrence. |
| Lowering | For each node kind and context, record evaluation order, the TIR operations and effects, and any refusal. Put specialization facts on typed values and identities. | Run observable differential cases against CPython and use regrtest. Never compare with the old frontend's IR: that comparison rewards a port. |
| Regions | Use typed transitions for `try`/`finally`, `with`, loops with `else`, generators and async. Model pending exits and cleanup, including a cleanup that replaces an exit or suspends. | Compare CPython's observable order, payloads and exceptions through normal and abrupt exits, nested cleanup, and suspension or resumption. |

The Rust differential compares the module namespace summary separately from
the nested block kinds, structure and resolved scope of each symbol. The
nested comparison covers the installed pinned stdlib, the Ruff parser corpus
and Molt's differential programs across Python 3.12–3.15. It found 51
file-target differences across 19,068 inputs. The Rust symtable now gives a
generic function's type-parameter block its implicit positional-default
parameter and visits the `else` suite before handlers when collecting bindings
for Python 3.12. All four corpus comparisons pass with these rules.
The lowering rules supply runtime evaluation order independently.

One code-object witness is an enclosing parameter
that a class body also assigns as a class attribute. On all four pinned CPython
minors the class symbol is local, a nested method reads the outer cell, and the
class code object lists the spelling in both `co_names` and `co_freevars`.
The enclosing function's `co_cellvars` keeps the captured parameters in
parameter order. The Rust code layout now orders captured fast locals by
their slots, then appends cell-only names in lexical order. The layout test
covers positional-only, keyword-only and variadic captures alongside
cell-only locals. [CPython code-object layout](https://github.com/python/cpython/blob/v3.15.2/Python/assemble.c#L453-L533)

The module and binding oracles share one parse and symbol table per source.
Broadening the module check to the compiled-program corpus exposed comment
words erroneously retained in debug f-string prefixes. The metadata projection
now gives debug f-strings and template interpolations the target's source
text behavior without changing the original span. In the pinned 3.12, a hash
inside a quoted expression can truncate the debug prefix. The later pins
track quoting and escapes in that projection.
[CPython 3.12 tokenizer](https://github.com/python/cpython/blob/v3.12.16/Parser/tokenizer.c#L360-L417)
· [CPython 3.15 tokenizer](https://github.com/python/cpython/blob/v3.15.2/Parser/lexer/lexer.c#L105-L220)

Complete the node-and-context census before writing the emitter. The agent that writes the
sheet reads the frozen donor for observable behavior the model may have
missed. The implementer works from the sheet ([clean room](#the-switch-adopted-2026-12-23)). Preserve required
effects, record each Molt fact or refusal with its authority, and pair every
discarded artifact of the old implementation with a CPython witness. Use the
existing `op_kinds.toml` authority for TIR operation kinds and effects. Keep one
typed lowering dispatch over the reviewed rules.

The December 6 census at `cf29db1dcf14` identified 58 syntax handlers plus
14 node kinds lowered inside parent handlers, 168 string comparisons and
four separate control-flow stacks. Its call-graph reachability counts identify
where to inspect emitted behavior. Before adoption, each row needs an
evaluation and effect witness and the source context in which it applies.

| Existing mechanism | Successor rule |
|---|---|
| A host name can denote an isolated comprehension target and a global in a sibling comprehension. | The symbol pass records the entry and module-local symbol ID for each load, store and deletion before PEP 709 merges symbols. The analysis carries sets of IDs through child scopes. `ScopeTree` shares declarations, indexes evaluation regions and projects cell owners into those regions. Generated operations such as class metadata stores name their destination explicitly. |
| Nearly 100 checks compare a generated function name with `molt_main`. Method recognition can depend on the receiver spelling. | Read the typed lexical owner kind and the first positional parameter's binding. Apply a callable specialization only where a proven callee identity and its effects support it. |
| `Call` dispatch interleaves spelling matches, argument assembly, receiver checks and several emitters. | Use one argument schedule for analysis and lowering. It separates evaluating and materializing operands from binding their values to parameter slots. A proven builtin or callable identity can select specialized TIR. Use the compiled generic binder when the specialization cannot be proved. |
| Separate try, handler, exception and loop stacks require consumers to recover the same nesting again. | Give each active region one typed entry. Return, break, continue and raise carry their pending exit through the same unwind rules. Suspension preserves the live regions and the completion or exception to restore on resume. |

### Lowering rule families

The model is indexed by the discriminant of `Node`, its operand role and its
target. Definition ownership, lexical storage and active regions provide the
remaining context. Structural child nodes participate in their parent's rule.
The settled source maps each site to its binding owner, storage identity and
lookup order. Keep that answer independent of the region in which the site
executes and the original spelling used for diagnostics. Class mapping reads
can probe a namespace before a cell or global. A class-local name can also
forward an outer cell to a child. An inline comprehension's temporary binding
can share a spelling with the binding it restores on exit.
A fast comprehension target can borrow a slot that a suspended frame
already publishes as a cell. `InlineCell::Borrowed` preserves that
representation for both operations without giving the target a lexical
capture. An exception handler retains a `BindingId` through every exit.
Cleanup reads the activation's current cell because an inline capture
can replace it after the exception was stored.
A private inline target starts missing once per comprehension evaluation.
The target store dominates its filters, inner loops and result. An earlier
read, including a read in its own iterable, checks for a missing local.
After a refusal, diagnosis resumes with both the outer homes and their
original slot representations. The symbol pass marks frame homes that an
inline target can take. In an ordinary frame, a declared cell in such a
home retains its own reference before any take, including on a path to
exception cleanup. Other declared cells keep the frame view. A suspended
frame rereads the cell from its task slot on each use.

A captured inline target sharing a free name saves the fast slot, but
cell creation replaces the free cell for this activation. An inner target
can replace it again. Reads, writes and captures therefore use the current
cell at that address. An earlier closure retains the cell it captured.
Normal exit and refusal unwind the saved slot kinds in reverse order
without copying the slot values on entry to each control region (HF-1452).

The symbol pass keeps CPython's declaration order and free-name propagation.
A child can add a global declaration, shadow a type parameter or discard
a bound name, so the current implementation copies the inherited symbol
sets for each child. `analyze_block` classifies a reference as free before
all enclosing cells and inline regions are settled. `index_bindings` then
projects the physical owner from the settled ancestors once per block
and symbol. This walk and the copies still cost work. A future pass can
carry the owner with the inherited ID and save only each child's changes.
The declaration collector still uses spellings for mangling and for the
observable sort of cell and free names. Counts, augmented reads and writes
consume module-local IDs. Capture layout carries IDs after the symbol pass
matches declaration spellings to the child's free names. Frame binding
enumeration and lookup of synthesized accesses still use spellings.
The typed IDs in this table belong to this source and cannot index a separately interned CFG table.

The rows below establish the order and effects the typed emitter must preserve.
They name existing TIR primitives where the correspondence is known. Consult
the opcode table for the effect and ownership of a primitive. Check the exact
node, context and target against the corresponding behavior witness before
marking its emitter ready.

| Syntax | Context or evaluation rule | TIR and observable obligations |
|---|---|---|
| `Module` | Run the selected module initializer in the admitted module identity. | Register the initial namespace and preserve statement and import execution order. A deferred dependency or unused definition can affect publication without executing here. |
| `FunctionDef`, `Lambda`, `Arguments`, `Arg` | Evaluate decorator expressions and defaults in the enclosing evaluation region. Use the target's generic and annotation scopes for the applicable remaining operands and body bindings. | Create the callable with its code layout and captured values. Apply decorators in reverse order before binding the visible name. A generator, coroutine or async generator enters its body when activated. |
| `ClassDef`, `Keyword` | Evaluate decorators in the surrounding region. Evaluate generic class bases and keywords in the type-parameter region. Resolve bases and prepare the mapping before executing the class body. | Preserve custom namespace reads and writes, metaclass and descriptor callbacks, implicit class cells and definition order. Apply decorators before publication. A static class layout requires proof of its prerequisites. |
| `TypeAlias`, `TypeVar`, `ParamSpec`, `TypeVarTuple` | Use the target's annotation scopes and evaluation phases. | Create type-parameter and alias identities, defer the appropriate bound, default or value, and preserve class namespace visibility. The scope of the type parameter differs from its definition-time expression scope. |
| `Name`, `Global`, `Nonlocal` | Resolve the load, store or deletion through the admitted lexical owner. Declarations affect compilation. | Use an SSA local, closure slot, module binding or namespace access as required. Preserve unbound-local, unbound-cell and name errors and the relevant fallback lookup. |
| `Attribute`, `Subscript`, `Slice` | Evaluate the receiver and index or slice operands once in their owning context. | Use `LoadAttr`/`StoreAttr`/`DelAttr` or `Index`/`StoreIndex`/`DelIndex` and `BuildSlice` where applicable. Preserve descriptor, item and index callbacks and their errors. |
| `Assign`, `NamedExpr`, `Delete`, `AnnAssign` | Evaluate an assigned value before its target. Visit chained targets and deletions in order. Use the target's annotation policy for namespace annotations and the annotation-only target form. | Bind through the target's storage operation. A named expression returns the value it binds. An annotation can contribute a binding or metadata even when it has no runtime expression. |
| `AugAssign` | Evaluate the destination and load its value before the right operand. Keep the evaluated destination until writeback. | Use the in-place operator's fallback and write back to the original destination. The operator and store can independently raise or invoke callbacks. |
| `List`, `Tuple`, `Starred` | The load role builds a display, the target role unpacks, and the argument role follows the call plan. | Use the display builder or `UnpackSequence` and the appropriate starred unpacking. Preserve iterable acquisition, iteration, arity errors, and the stores completed before a nested target fails. |
| `Dict`, `Set` | Evaluate and insert or expand items at the target compiler's batching boundaries. A dict pair evaluates key then value. | Use `BuildDict` or `BuildSet` and their update forms. Preserve when hash, equality and mapping callbacks run, including grouped displays where expression evaluation precedes insertion. |
| `Constant` | Admit the exact Python literal for the target, preserving source decoding and literal identity rules. | Use the matching constant operation or established literal representation. Keep surrogate code points, bytes, large integers and floating-point bits distinct. |
| `BinOp`, `UnaryOp` | Evaluate operands in order, then apply the typed operator. | Preserve reflected and in-place slot priority where applicable, result representation and runtime errors. Narrow dispatch or operand representation only under proved premises. |
| `Compare`, `BoolOp`, `IfExp` | Evaluate each comparison operand once and short circuit comparison and Boolean chains. Evaluate just the chosen conditional expression. | Use branches and value joins. A truth test may call Python or raise. Retain the short-circuit operand or comparison result and use a Boolean only where the context requires one. |
| `JoinedStr`, `FormattedValue`, `TemplateStr`, `Interpolation` | Evaluate holes and format specifications in the target's order. Keep template expressions and conversions in the template's representation. | Format string fields at construction. Preserve interpolation metadata and deferred formatting in template values. Admit target-specific syntax before emission. |
| `Call`, `Keyword`, `Starred` | Evaluate the callee first. Schedule positional expressions before keyword expressions, even when a keyword is spelled before a starred operand. Materialize each evaluated value at its scheduled push, expansion or merge. A failure cancels later scheduled steps. | Select `DirectCall` or a proved method form only when the identity, effects and argument binding agree. Otherwise use the compiled generic binder, preserving each step's failure and reference transfers. [Call argument binding](../spec/areas/compat/contracts/call_argument_binding_contract.md) |
| `Import`, `ImportFrom`, `Alias` | Read the settled provider for the site. Execute the initializer and from-list operations for each request in source order. | Use the admitted module import and publication operations. Preserve cyclic partial initialization, missing-parent and from-list errors, star reads and alias stores. A provider answer does not execute the import. |
| `ListComp`, `SetComp`, `DictComp`, `GeneratorExp`, `Comprehension` | Enter the outer iterable from the enclosing owner. Evaluate the inner clauses and filters in iteration order, with independent target bindings. Generator construction acquires the outer iterator before deferring the body. | Use `GetIter` and `IterNext` or the async equivalents. Restore inline target storage on exit, retain genuine target captures, and preserve the order of dict key and value evaluation. |
| `If`, `For`, `While`, `Break`, `Continue` | Follow the chosen branch or loop edge. Exhaustion or a false loop test enters the loop's `else`. Break leaves it. | Use an explicit branch or conditional branch and the appropriate iteration protocol. Lower abrupt edges through the active regions. Async iteration only treats the selected next operation's stop exception as exhaustion. |
| `With`, `WithItem` | Acquire each manager and its exit method, enter, then bind its target. Previously entered items remain live through acquisition of the next one. | Reuse admitted context-manager calls and exceptional edges. Run exits in reverse, using the active exception or normal-exit arguments. An async enter or exit can suspend. |
| `Try`, `ExceptHandler`, `Raise` | Dispatch failures from the protected body. Run the else suite only after normal completion. Keep matching, handler lifetime and finally cleanup distinct. | Route raised and reraised exceptions with cause, context and traceback. Keep exception-group matching and recombination distinct from ordinary handlers. Run pending exits through the region table. |
| `Match`, `MatchCase`, `MatchValue`, `MatchSingleton`, `MatchSequence`, `MatchMapping`, `MatchClass`, `MatchStar`, `MatchAs`, `MatchOr` | Evaluate the subject once. Match cases and alternatives in order and evaluate the guard with the selected bindings in place. | Keep type admission, ordered extraction, equality and guard effects explicit. Class patterns perform their ordered attribute extraction before subpattern comparisons. A wildcard can avoid extraction only when the target protocol permits it. Preserve binding behavior after guard failure and continue to the next case. |
| `Await`, `Yield`, `YieldFrom`, `Return` | Apply the activation kind's suspension or return rule. Carry values and exception state across resume, delegation and cleanup. | Use the existing state and yield operations and `StateDispatch`. A return or raise routes through active cleanup before completing the activation. |
| `Assert`, `Expr`, `Pass` | Assert evaluates its message only on a failing test when enabled. An expression statement evaluates and discards its result. Pass takes no action. | Preserve truth callbacks and failures, discarded-result effects and observable retirement. |

Four pinned CPython executions distinguish two call forms. In
`f(k=keyword(), *items())`, the callback order is `items`, `keyword`, then
iteration. With an ordinary positional operand before the star, iteration
precedes `keyword`. The same executions show a small dict display evaluating
both key/value pairs before calling their hashes. These cases rule out a model
that evaluates and materializes each operand in one step.

### Region transitions

An edge into a fused consumer resumes the yielded activation exactly when
the old header dominates its source. A forward walk from the body can
cross a break and the enclosing loop's latch, misclassifying the next
activation as a resume. Only an executable entry establishes identity.
See [LLVM loop terminology](https://llvm.org/docs/LoopTerminology.html)
(Apache-2.0 with LLVM exceptions). Use the existing full CFG dominators.

A suspended protected region keeps both its label and whether it has
already pushed its exception level. Replaying a lexical marker cannot
push again or make an existing level lazy. Either error changes which
handler the next pop removes. See CPython 3.15.2 `Python/codegen.c`
5289–5298 (PSF-2.0) and [pushdown exception analysis](https://arxiv.org/abs/1302.2692)
(research only). Joining just the target labels discards stack order.

A pending completion carries its value or exception identity and its typed
destination. Synchronous edges pass live values through TIR block arguments.
A suspension stores captured values and the pending completion in the existing
frame layout and resumes through `StateDispatch`. SSA values end at the
suspension boundary. The opcode effect and ownership definitions
determine where a reference moves, remains live or must be released. A
potential failure takes its exceptional continuation with the ownership
state after the committed prefix. Releases can invoke callbacks and must
keep their observable order. The pending raised exception and the active
caught exception are separate state. The TIR edges and frame slots carry
these transfers. Verify ownership before and after transformation, including
references retired when a cleanup replaces its pending completion.

| Region | On ordinary completion | On abrupt edge or resume |
|---|---|---|
| Loop | Finishing an iteration goes to the next test or item. Finishing the iterator or failing the test leaves through the loop's else suite. | Continue unwinds intervening cleanup back to its loop. Break unwinds out of that loop through its exit, skipping else. Release an owned iterator on each applicable exit. |
| Protected body and handlers | A normal protected exit enters else. A handled exception installs the handler's exception state and clears its target on exit. | A protected failure tries handlers in order. Failure in a matcher, handler or else suite leaves the handler search. Restore the prior caught exception. In `except*`, split and recombine subgroups and reject forbidden exits at compiler admission. |
| Finally | Enter cleanup with the pending completion. Falling through reinstates it. | A new return, loop exit or exception can replace it. A cleanup suspension preserves the pending completion, active exception and resume destination. |
| Context manager | Run a captured exit method with the normal-exit arguments and discard its return value. | Pass the current raised exception on an exceptional exit and test the exit result for suppression. A new failure replaces the pending exit with the required exception context. An ordinary return, break or continue stays pending across cleanup. |
| Generator, coroutine or async generator | Resume at the recorded state and route completion according to the activation kind. | Distinguish sent values, thrown exceptions and close. Forward the applicable operations to a delegate, preserve the live cleanup state and apply stop-exception translation at the proper boundary. |

All four pinned CPython targets also preserve a return value when a nested
finally suite yields before an outer finally runs. The witness observes the
initial return expression, the yielded cleanup value, the outer cleanup on
resume and the return payload in `StopIteration.value`. Qualify the region
emitter with a replaced completion, a caught exception, callback failure
after a committed prefix, reentrant release, and cleanup resumed by send,
throw and close.

Syntax admission errors, 0216 restrictions, and admitted behavior whose
implementation is still missing are distinct outcomes. Keep source locations
and reuse existing diagnostics. Never turn a callback failure or a catchable
binding error into a compile-time restriction. Each admitted source operation
has one Rust emission owner. Missing specialization evidence selects compiled
generic operations and the Molt runtime. A semantic gap inside the verified
contract blocks the cutover until the corresponding generic operation or
sound specialization exists.
Qualify the complete selected closure on an ordinary build miss. Account for
each syntax role and target as lowered, implemented by an existing compiled
runtime protocol, or excluded by the linked contract with its specified
timing. Prove that admitted generic operations run on identity-guard misses,
including rebound descriptors and defaults. Preserve imported syntax errors
as runtime diagnostics from the refused provider when a guest can catch them.
Include a dormant imported dependency in the witness so that graph admission
and execution are independently observable.

The public cutover makes the new translator the only source frontend. Delete
the Python frontend, SimpleIR and its lift in the same change after migrating the
consumers and qualifying the ordinary native and linked Wasm routes. A verified
build-record hit still returns before compilation. A miss must use the Rust
owner. Add no test that compares the two implementations.
`test_rust_static_truth_matches_python` still does; it leaves with the donor.
CPython is the only oracle.

- **Specification by recorded behavior.** Syzygy (arXiv 2412.14234) translates C to safe Rust by
  translating code and tests together, guided by I/O, types and aliasing mined from running the
  original. Under the switch the recorded
  behavior is CPython's, over the stdlib closure and the benchmark corpus, never the donor's.
- **Equivalence by cross-language differential testing.** FLOURINE (arXiv 2405.11514) checks I/O
  equivalence of a translation by differential fuzzing, with no existing tests needed; VERT
  (arXiv 2404.18852, ASE 2025) verifies an idiomatic candidate against a mechanically produced
  oracle. Under the switch that oracle is CPython 3.15.2 and the judge. Where the
  donor is wrong, keep a CPython witness, the corrected expectation and the affected product test.
- **Dependency order, full context, compile feedback.** RustRepoTrans (arXiv 2411.13990) measures
  94.8% compile errors when repository context is missing. Implement dependencies in order,
  with callers and callees in view. Deliver a complete exercised source owner; the switch
  removes the legacy path.
- **Design, not transliteration.** ty (Salsa queries over a per-module semantic index) and pytype
  (one file at a time against its dependencies' `.pyi` summaries) show the target structure:
  per-module results computed from source and dependency summaries. The Rust code is written to
  that structure; CPython's behavior decides equivalence.

### The lowering model in Rust

`runtime/molt-ir/src/tir/lowering_model` holds the rows above as closed Rust types. The emitter
reads them and holds no lowering rule of its own. molt-ir takes no dependency on molt-discovery;
the emitter crate owns `node_kind(&tree::Node)` and the symbol-table mirrors, each one exhaustive
match. rustc is the coverage check: every table is an exhaustive `match` or a const-asserted
slice, so a new node kind, op meaning, region or exit fails to compile until it has a row.

| Family | Rows | Check |
|---|---|---|
| Node rules (`nodes::rules`) | 202 rules over 73 node kinds: 149 lowering, 53 refusal | exhaustive match; const assert that every kind has a rule |
| Op meanings (`LoweringOp`) | 158; each maps to an existing `OpCode` (with an `OpKind` origin where the carrier is `Copy`) or to a typed runtime entry (`Emit::Runtime`) | const assert that every origin agrees with `kind_to_opcode_table` |
| Refusals (`RefusalKind`) | 64: 58 errors, 6 warnings, with CPython-exact text per minor | messages checked against 3.12.16, 3.13.18, 3.14.10 and 3.15.2 |
| Regions (`region_exit`) | 13 regions x 7 exits = 91 cells over 29 actions | total tuple match |
| Binding (`binding_route`) | 7 storage routes over the symbol table's scope, block, context and class view | total match |

Rows dropped as accidents of the Python frontend, with the reason:

- 212 frontend refusal sites: lowering gaps (93 unsupported operand values, 23 call targets,
  the rest similar). A gap is a readiness failure, never a refusal row. The 64 refusal rows come
  from CPython; contract 0216's clauses are runtime `TypeError`s, so none is a compile-time row.
- 168 name-keyed cases (100 test `molt_main`): identity is typed, so the module role comes from
  the admitted module identity, not its spelling.
- Four parallel region stacks (loops, handlers, finally, with): one region stack and one table.
- About 253 frontend op spellings fold to 158 meanings; one frontend spelling per alias is gone.

Six meanings lower to a typed boxed call over the shared native and Wasm ABI (`Emit::Runtime`):
`MatchSequenceTest`, `MatchMappingTest`, `MatchKeys`, `MatchClass`, `TypeAliasNew` (`RuntimeFn::TypeAlias`)
and `TypeParamNew` (`RuntimeFn::TypeParameter`). Their work is an allocation or a protocol call, so a
TIR primitive would give the backends nothing to select. A generic class also makes its implicit base
in the type-parameter scope (`RuntimeFn::GenericBase`). It is a separate entry because it calls
`typing._GenericAlias`, which a program can replace. `UnpackStar` is a TIR primitive (CPython
`UNPACK_EX`), whose `StarShape` payload holds the target count before the star; the results are the
arity authority, as for `UnpackSequence`. No meaning lacks an emission.

### Facts born in the front half

The tree and symbol table hold some facts only at emit time. The emitter records them in typed
side tables keyed by op or value id; the fact engine proves or widens them. Rule-placed facts are
`BornFact` through `Step::Attach`; the builder gives every op its ordinal (emission order within
its function), its innermost region and minted `FunctionId`/`ClassId` (keyed by symbol-table block).
HF-1070: `FunctionId` is a dense index renumbered on reorder, so beside it the builder mints a
`FunctionKey` (module path, qualified name, occurrence) at `Defer`, and a `CallSiteKey` (function
key, pre-order ordinal of the call, decorator or class build in the function's own tree) at
`CallSchedule`, `ApplyDecorators` and `ClassBuild`; both types live in `lowering_model`.

| Mechanism | Fact needed | Held at emit? | Hook | Answer |
|---|---|---|---|---|
| Direct method calls, receiver cones (HF-847, HF-825) | exact class at allocation; typed `FunctionId` at lookup | identities of each `def`/`class` and a module's binding sites per name: yes; other modules' writers and a receiver's class: no | builder mints ids at `Defer`; `Bind(Name)` of a definition records name to id in the module summary | ids born here; exact class and cones born later (fact engine) |
| Profile-guided specialization | stable call-site identity | yes | `CallSiteKey`, source-derived, never op order | born here (HF-1070) |
| Container element types (the "unknown element type" refusal) | element type on the container value | literal displays only | `Attach(ElementSeed)` on list, set, tuple and dict loads | seed here; computed elements born later |
| Compact containers, storage strategies | representation per allocation site | allocation site only | op ordinal is the site id | born later (representation plan); physical choice stays out of the front half |
| In-place reuse | ownership at last use | no (needs SSA liveness) | `Discard`, `Unbind` fix release order only | born later (drop insertion) |
| Stack maps for frames and exceptions | safepoints with handler and region; live values | region path: yes; live set: no | builder records innermost region at each op; `Enter`/`Leave`/`Suspend` | region path born here; live set born later |
| Multi-value return (V6) | `ReturnShape::Tuple { arity }` | per `return` only | `Attach(ReturnSeed)` on `Return` | seed here; shape born later (all returns and callers) |
| Per-class finalizer (HF-1065) | class or a base defines `__del__` | own body: yes; bases: no | `Attach(OwnFinalizer)` on `ClassDef` | own born here; MRO join born later |
| Generator-expression layout (HF-1067) | frame layout as static data | yes: locals, cells, suspension points, owned iterators | `Attach(ActivationLayout)` after `Defer` of a body | born here; HF-1067's lane owns the runtime consumer |
| Image-heap constants | literal and pure-body marks | literals: yes; purity: no | `Const*` ops; `Attach(ImageLiteral)` on constant tuples | literals born here; pure bodies born later (effects) |

Rule 1 (HF-1068): the emitter writes no string-keyed attr. Every payload is a typed field or a typed side
table keyed by op or value id. Debt, which only shrinks (HF-1068's first evidence): the SSA lift
wrote 34 keys backends read at the start of this migration. Integer and boolean constants carry
inline scalars and float constants carry exact IEEE bits in `OpPayload`. String, bytes and wide
integer constants carry an owned literal payload. It preserves the wire distinction between text
and bytes, including the surrogate-safe bytes of a Python string. GVN reads the typed payload.
Exception edges and field access carry their own label and
byte-offset payloads. The field payload preserves the plain access, guarded fallback and probe
contracts through TIR verification, optimization, serialization and shared lowering.

The SimpleIR lift admits the text field once under its generated op-kind role.
Named operations intern it in the existing TIR name table.
Literal operations own their text or bytes through the literal payload.
Bound compiled and runtime calls carry FunctionId and RuntimeFn.
Frame and native routes carry the existing typed routing facts.
Each role's reader uses that carrier through cloning, optimization and both backends.
Serialization validates the role and remaps interned names with the function.
SimpleIR emission projects text from the carrier at the wire boundary.
Remove map writes and reads together for each complete producer family.
Retire the attr key after the last family and reject it on typed families during migration.
Cranelift similarly models fixed-width instruction immediates as typed values
([immediate operands](https://docs.rs/cranelift-codegen/0.126.1/cranelift_codegen/ir/immediates/index.html)).
Prepared TIR cache keys include the serializer's wire-format identity even in explicit directories.
Origin, runtime entry and callee
are typed. Named operations carry a `TirNameId` interned during SSA construction. Definition,
allocation and runtime-candidate facts live in `OpDefinitionFacts`. Exception and frame facts
live in `ExceptionFrameMetadata`. `OpRouting` carries typed task, container, class, builtin,
runtime and native-callable identities. `TirOpFlags` holds execution and ownership facts and the
typed runtime requirements. The opcode payload will own these facts when their carriers move.
The SimpleIR keys (`_simple_out`, `_simple_result_N`, `_var`, `_simple_var_operand`) die with SimpleIR.

HF-1086 carries the document's `FunctionId` through deferred body materialization,
optimized TIR custody, splitting and terminal archive admission. A split keeps the
stub's row and appends each chunk with its origin row recorded. The passes report
changed rows directly so archive admission retires the matching local summary and
digest. Cache wire resolves linker symbols against the current document when it
decodes a body.

Rule 2 (HF-1068): the emitter builds IR only through a builder (create block, append op, add block
argument, attach fact), never by constructing `TirOp` or `TirBlock`, so the storage can become an
arena or a Cranelift-style data-flow graph later.

The `ConstBool` audit at `e137666afe` counts 33 files that encode its shape, classification, or
execution, including generated copies and source-text test pins. Registry and generator rules
live in `runtime/molt-ir/src/tir/op_kinds.toml:823,1146,1463,1535,1601,1655,1832,4451,5316,6616`,
`tools/op_kinds/schema.py:331,346`, and `tools/op_kinds/render_rust.py:2279,2387`. Projections
live in `runtime/molt-ir/src/tir/op_kinds_generated.rs:292,31967,32245,33771,36163,43364,44003`,
`src/molt/frontend/lowering/op_kinds_generated.py:1735,4712`, and
`src/molt/_wasm_abi_generated.py:18449`. The source literal, frontend wire shape, and
literal classification live in `src/molt/frontend/visitors/expressions.py:392`,
`src/molt/frontend/lowering/serialization_basic_ops.py:134`, and
`src/molt/frontend/lowering/serialization.py:69`. Admission, construction, verification,
printing, cache encoding, and SimpleIR projection are in `runtime/molt-ir/src/literal_payload.rs:129,217`,
`runtime/molt-ir/src/tir/ssa/op_lowering.rs:162`, `runtime/molt-ir/src/tir/ops.rs:360,813,880,1390`,
`runtime/molt-ir/src/tir/verify.rs:570`, `runtime/molt-ir/src/tir/printer.rs:203,433`,
`runtime/molt-ir/src/tir/serialize.rs:140,336,453`, and
`runtime/molt-passes/src/tir/lower_to_simple/op_lowering.rs:142`. The typed lowering model,
scalar representation, and frame splitting classify it in
`runtime/molt-ir/src/tir/lowering_model/ops.rs:64,263`,
`runtime/molt-passes/src/representation_facts.rs:885`, and
`runtime/molt-passes/src/tir/lower_from_simple/frame_split.rs:613`. Rewrite decisions consult
or assign its payload in `runtime/molt-passes/src/tir/passes/canonicalize.rs:66,319`,
`runtime/molt-passes/src/tir/passes/sccp/mod.rs:1090,1139`,
`runtime/molt-passes/src/tir/passes/gvn/keys.rs:41`,
`runtime/molt-passes/src/tir/passes/check_exception_elim/classify.rs:21`,
`runtime/molt-passes/src/tir/passes/value_identity.rs:113`,
`runtime/molt-passes/src/tir/passes/type_flow/class_tests.rs:47`,
`runtime/molt-passes/src/tir/passes/local_raise_transfer/virtualize.rs:903,1234`,
`runtime/molt-passes/src/tir/passes/inliner/packed_wrapper.rs:409`, and
`runtime/molt-passes/src/tir/passes/inliner/packed_read.rs:333`. The shared walker and
constant lowering use `runtime/molt-backend-native/src/codegen_ssa/walk.rs:171` and
`runtime/molt-backend-native/src/codegen_ssa/constants.rs:124`. Cranelift emits the bit at
`runtime/molt-backend-native/src/native_backend/codegen_builder.rs:495`. LLVM native and
Wasm share `runtime/molt-backend-native/src/llvm_backend/lowering/codegen_builder.rs:798`.
Those immediate paths have no runtime entry. `tests/test_gen_op_kinds.py:1301,1434,1564,1804,2509,2561,2570,3910`
checks the registry and pins generated text. At the same density, 33 files per operation across
158 TIR op kinds would mean 5,214 file-operation incidences for generators and ratchets to
police. The first approved regret, HF-1080, puts the meaning in one definition that the
reference interpreter, rewrite rules, and lowering all read. HF-821 locates that definition
in an operation body over a small set of TIR primitives. For `ConstBool`, the definition binds
the typed boolean immediate to its result. Verification reads the same signature, folding
reads the same body, and backend builders choose the instruction for the primitive.

[Executable TIR](foundation/25_op_kind_registry.md#executing-the-definition-hf-1069-hf-1075-hf-1080)
connects editable functions, execution and validation in one dependency
chain. Arithmetic, integral bitwise operations and rich comparisons now
reach test execution across the SimpleIR round trip and the two target
plans. The C API and the compiler share the comparison identity through
the layout-independent leaf. The oracle now uses the operation registry's
value identity when replaying SSA moves. A reduced witness must reproduce
the first wrong result at the same typed pipeline position. Batching many
observations in one program amortizes the measured compiler rebuild for
each backend. The next cost to remove is that rebuild on unaffected edits.
Keep the compiled-function comparison independent of the operation body
when extending to guards, runtime effects and emitted instructions. Carry
the verified borrow into the production phase transitions (HF-1077) when
the pass manager can name each invalidated invariant. A mutating pass must
return evidence for its output phase before that phase's consumers run.
Use the same transfer function on constants and intervals in the lattice
solver (HF-1076). Keep reachability and sparse edge scheduling in the
solver, and expose its converged result as a typed query. The test-only
borrow and the shared arithmetic transfers are partial implementations.
Neither the whole-program solver nor the typed pass sequence has landed.
The 1,000× target still requires matched product builds. Measure function
validation separately from rebuilding its test binary and from compiling
a product.

#### Following a call across a transformation (HF-821)

Use the result of a program's entry row as the observation, including the
ordered output, pending exception and exit when it calls the runtime. The
immutable host compares returned values and unhandled numeric exceptions.
The runtime test image supplies object identity, mutation, frames, calls
and output for the entries admitted by their typed ABI. A missing host
effect is a refusal. Never count that program as agreeing or blame the
next stage that can execute it.

The stepper borrows the module for one immutable phase. It resolves
`FunctionId` through `TirModule::body_index` and binds the operands through
`static_call().bind()`, just as the inliner does. The function table can
contain externs and its order can differ from the order of bodies. The
inliner fixture exchanges the two rows' positions in the body vector to
exercise that distinction. One suspended call owns the caller's sparse
registers, block and instruction position. Return binds the result tuple
in parallel and resumes after the call. All frames spend the same fuel.
Reaching the same callee twice verifies it once per borrowed module.
A new phase invalidates the entire borrow.

The shared boundary matters at startup. On the 3,472-file differential
selection at `75a95b058e`, the local 3.12 frontend parsed 3,465 programs.
Every parsed entry started with code-slot initialization and reached
module creation, namespace code, a code-slot write and frame entry in
its first 18 operations. Seven syntax errors remain outside this
planning sample. This count measures frontend demand only.

`code_slot_prefix` in `runtime_abi.toml` separates a raw program slot or
count from borrowed Python objects. Both the walker and the test image
consume `TirOp::code_slot_call`. The invocation reads the same code-slot
bindings that the frontend supplied to the linker. A raw coordinate must
never enter Python argument binding just because it occupies an i64.
The same restriction excludes a trampoline's argument-vector pointer.
Literal cells share the payload decoder and runtime fill, including
surrogatepass strings. The test image retires each frame on return or
refusal. An exception observer transfers only its handler payload. The
physical result of a checked invocation stays outside that payload.

`tests/molt_diff.py --tir-reference` and safe generation in
`tools/fuzz_compiler.py` select the runtime libtest artifact once through
the runtime gate's Cargo metadata and image checks. Each build
publishes its input through `--emit-ir`. Each observation starts a new
runtime transaction, uses the program exit boundary and compares the
output through shutdown. A matching run requires the exit status and both
streams from every selected target. Trace collection is opt-in and adds
no runtime dependency to a compiler build. Unresolved raw trampolines,
unbound providers and suspended frames still need executable ownership.
An initial discrepancy identifies the frontend-to-TIR boundary. A shared
runtime defect remains possible until a smaller independent witness
separates it from the frontend.

Cranelift selects native target facts. LLVM selects LLVM facts for native LLVM and WASM.
Replay derives the callee signatures from the document as the production
module driver does. The oracle supplies the byte count of stdout followed
by both raw streams, so even a non-UTF-8 write survives the comparison.
An unavailable build has no backend verdict. Counts cover only complete
agreement across the selected targets, including all selected files in the
denominator.

A runtime-bound call enters through the existing trampoline after argument
binding. The published function's code slot selects the body. A fresh
activation borrows its own register file and shares the program's literal
cells, method records and fuel. A row-local pass can reuse an observation
only when execution read neither the changed row's signature nor its body.
A module change always invalidates that observation. Finalization sees a
snapshot of the module before the first leaf and updates it as each leaf
and caller completes. The current row is borrowed at each boundary.

The module driver exposes its actual mutating boundaries to a typed
observer. Function passes carry their registry identity and occurrence,
including the cleanup pipeline. Reduction retains the first differing
boundary and the exact original and changed values. A restore or a later
canceling rewrite cannot erase an earlier difference. A disagreement
before the first pass still needs independent evidence to distinguish
frontend translation from an incorrect shared operation definition.
The runtime boundary must consume the actual `RuntimeFn` and its
generated context, machine signature, ownership and exception contract.
Keep mutable handles out of SCCP's immutable lattice. A missing code slot,
an unsupported suspension or a missing exception continuation is a refusal.

The existing compiler fuzzer admits the target's pinned CPython once per
campaign. It uses the differential comparison law on losslessly decoded
stdout, stderr and status. The old stdout-only decision accepted a guest
that exited 1 after the same output as a successful reference. A smaller
source is retained only with its own reproduced observations. The hourly
rate counts completed comparisons and distinct mismatching output pairs
over campaign wall time, excluding subsequent reduction. Two different
defects can produce the same pair. This metric does not count root causes.

The pass fuzzer compares a generated graph with its printed and reparsed
form before checking passes through terminal lowering. It also accepts
saved text witnesses through the canonical reader. Local definitions and block arguments supply operands,
edges carry the target's argument count, and return keeps a computed
value live. Verification and representation checks alone provide no
output evidence. The scalar translation test pairs generated Python
and TIR, including compositions whose second operation reads a value
live across the first expansion. Keep the compiled Python check independent
of the TIR evaluator.


Purity: each rule row is a function of (node, its module's symbol table, tables), plus the settled
import provider for `Import` rows and the module slot table for global routes, both per-module
inputs. Ids are keyed by symbol-table block, never by a global counter; constants intern in a
per-module merge after parallel per-function emission. One exception: `ClassNamespaceLayout` reads
the methods' `self.<name>` stores, so it is a per-class summary, not per-function.

### Function and runtime identity across stages (HF-1086)

**Removing the reverse translator from production, 2026-12-13.** Cranelift and
LLVM retire source operations after local optimization. All later transforms,
terminal ownership and rewritten-function dumps use typed bodies. The reverse
translator remains in test fixtures for the wire and its lift. Delete those
fixtures with the last wire producer. Source partitioning, including the
statement budget, continuation, frame and error protocol, still runs before
the lift. No post-cache pass re-creates source names, partitions the projection,
then optimizes the new chunks from scratch.

On molt-linux AArch64 at `23b52dff92` (probe `3950e4c0`), full-profile
`import threading` at the 2,000-op default projected two bodies and split
neither. At 500 ops the second pass projected 103 bodies and split six
into 15 chunks. Interleaved on/off/off/on builds printed `threading`.
The affected definitions produced 596,484 bytes with the second split and
361,160 without it. Summed Cranelift assembly durations for those definitions
were 742/658 ms with and 352/297 ms without. Process walls were 21.10/13.72 s
and 13.50/15.88 s respectively. The wall ranges overlap. Peak RSS fell from
342,932/327,740 to 319,408/316,548 KiB. The largest affected terminal body
grew from 970 to 2,163 ops, below the existing 4,000-op deferred flush budget.
The flush still fires at 16 functions or 4,000 terminal ops and admits a
single oversized body. This policy bounds accumulated work between flushes.

The second partition never bounded indivisible statements or growth after
module transforms. A 1,300-append function had 13,022 ops before and after
module optimization and 14,329 after ownership. Both routes emitted the
whole body and printed `1300`. This qualifies retirement of the redundant
pass on the measured cell. It gives no universal per-body size guarantee.

The December 7 census at `049f237222` found 25 joins on a name and 194 string-keyed
identity sites. Of those 219, 173 consume SimpleIR and can retire with it when the Rust
front half carries function IDs through to the backend. The counts below describe
overlapping families in that census.

| Family | Producer and typed identity | Consumers and cache replay |
| --- | --- | --- |
| Compiled entry roots | The generated ABI owns the `CompiledExecutionEntry` role. Addressed body admission resolves the legacy logical name once and attaches the role to the admitted row. The Rust emitter can supply that role when it creates the entry. | The addressed link projection and native shared-stdlib planner seed reachability from the role in the current row order. A resident lease retains the role with the admitted body, and a replayed lease supplies the current `FunctionId` by position. Persistent leases keep the existing body digest and wire bytes. Plain SimpleIR reachability, megafunction splitting and Wasm archive construction still admit entry roles from their source rows. |
| Compiled definitions, about 132 sites | The frontend scope builder attaches a local `FunctionId` and the stable `FunctionKey` at definition emission. Resolution binds use sites to that row using scope evidence. | Reachability, call binding, specialization, linkage, archives and both native backends consume local IDs. Prepared/terminal TIR and object jobs already store body-local relocation slots with linker-symbol targets. For Rust-produced bodies, record `FunctionKey` for an internal target and admit it against the destination function table before publishing the `FunctionId`. Verify provider scope, signature and relevant body or effect evidence as part of cache admission. External linkage retains its linker symbol at the object boundary. |
| Module and declaration joins, about 41 dotted-module sites and nine `ModuleCallableDeclaration` sites | The module resolver owns the module identity. Binding resolves names against that module's existing name pool and the function table. | Initializer roots, globals, published callable rows and linker projections consume the admitted identity. Persist stable module/provider identity and scoped name spelling where the pool ID is local. Replay re-interns in the destination pool and resolves the current row, including after shadowing or provider changes. Text literals stay data. |
| Runtime callable joins, about 24 sites, and builtin recognition, 72 name-based decisions | The generated ABI owns `RuntimeFn`. Resolution supplies builtin and method identities when binding is proved. Wire decoding continues to admit legacy symbols and preserve shadowable call targets until binding settles. | Link demand, target admission and Cranelift/LLVM imports carry `RuntimeFn`. Cache replay binds runtime identity to the selected ABI authority and admits current signature and target facts. Resolve builtin/method identity in discovery before its facts reach passes. |

Qualified runtime acquisition crosses the existing SimpleIR boundary as an export.
The decoder admits it as a generated `RuntimeFn` independently of an executed call.
Routing carries that ID through the addressed readers, SSA, rewrites and lowering.
Prepared TIR v44 rejects unknown exports. Even in an explicit cache directory,
the target contract includes the SHA-256 of the generated runtime ABI rows and
machine parameter types before formatting. A signature, ownership or effects
change invalidates reuse even if the export keeps its spelling. This conservative
whole-table dependency can invalidate unrelated entries. No timing gain is claimed.

Slice 1 replaces two addressed consumers of the entry-name join with typed entry roles.
The cold producer and the resident body share the same admission facts. The replay oracle
moves a host-only entry to a different function index, keeps it and its helper reachable,
retains the helper's runtime demand, and excludes an unrelated row at the old index.
Slice 2 removes two name lookups by carrying that role into terminal batch planning
and split protection. The addressed producer passes roles on both materialized and
resident rows. The legacy source route admits roles from its declarations before
splitting. Profile ordering moves the role with its row, and new chunks and
specialization clones have no published entry role.

Native stdlib batching keeps each body's source `FunctionId` across bucket
ordering so the existing document projection can bind extern rows directly.
Addressed application preparation carries the destination row through
retained linkage selection. Object-job assembly projects linker symbols at
the linkage boundary.

The first stable-definition slice uses the existing callee relocation boundary and proves
that independently cached, same-spelling definitions in different scopes bind to their
own provider after destination rows are reordered. A missing or changed provider rejects
the cached binding before publication.

The cache design follows three upstream mechanisms. Rustc persists `DefPathHash` and
resolves it to the current session's `DefId` when decoding a query result (MIT or Apache-2.0).
Cranelift caches a versioned code stencil and applies the current function's parameters when
replaying it (Apache-2.0 with LLVM exceptions). LLVM ThinLTO includes module identity,
imported modules, exports and symbol resolutions in the backend cache key (Apache-2.0 with
LLVM exceptions). Molt uses its own function keys, row rebinding and provider evidence.
[Rustc incremental compilation](https://rustc-dev-guide.rust-lang.org/queries/incremental-compilation-in-detail.html),
[Rust license](https://github.com/rust-lang/rust#license),
[Cranelift incremental cache](https://github.com/bytecodealliance/wasmtime/blob/main/cranelift/codegen/src/incremental_cache.rs),
[Wasmtime license](https://github.com/bytecodealliance/wasmtime/blob/main/LICENSE),
[LLVM ThinLTO cache key](https://github.com/llvm/llvm-project/blob/main/llvm/lib/LTO/LTO.cpp),
[LLVM license](https://github.com/llvm/llvm-project/blob/main/llvm/LICENSE.TXT).

## Each migration closes debt

Under [the switch](#the-switch-adopted-2026-12-23) the discovery, binding and lowering phases land as one change.
The driver (HF-982) follows later. The accounting rule holds for both.
A phase's move is the moment its debt is cheapest to pay. Before a phase's Rust implementation lands,
its design accounts for every open ledger row touching that phase: closed by the new design (how,
with its test), or out of scope with a reason and an owner. Nothing is carried silently. Approved
roadmap items that the new structure makes cheap land with it. A recorded test vector that captures a
defect is corrected to CPython's behavior, not reproduced.

| Phase | Open rows to account for (2026-11-28) |
|---|---|
| Discovery and binding analysis | HF-938, HF-926, HF-285, HF-226, HF-181, HF-693, HF-700, HF-791, HF-841, HF-900, HF-901, HF-971 |
| Frontend lowering (HF-981) | HF-847 (facts that cross calls), HF-203 (decorators matched by spelling), HF-254 (semantic fingerprint covers 165 files), HF-266 (lowering cache stored as JSON), HF-908 (edit latency) |
| No-change check (HF-250) and driver (HF-982) | HF-250, HF-252, HF-517 (guard overhead), HF-371 (`molt run` always links), HF-634 (first-exec scan of fresh binaries) |

### Native driver and incremental boundaries (HF-982, December 11)

Status 2026-12-13: this is design and measurement only. The experimental
implementation is not on main. HF-1133 holds its code shape.

Use a demand-driven action graph around the compiler. Keep semantic queries
inside the compiler revision. A command first asks for the requested product,
then for the link inputs it lacks, then for the missing code. On a hit there
is no reason to construct the graph below that answer. A compiler, runtime
and link provider are provisioned products. A source installation prepares
independent missing products within its Cargo and memory grant. An installed
compiler consumes the selected generation without invoking Cargo. Tool setup
remains explicit. A failed or ineligible operation cannot start another
compiler to reinterpret the request.

The image manifest binds the admitted guest version and tag, the encoded
registry fingerprints, runtime archive and callable projection. Setup
takes the version from the same target owner as the compiler. On a miss
the launcher checks configuration against that image and forwards the
registry bytes unchanged. The backend owns the registry layout. This
keeps the layer-one launcher independent of the runtime object model
and keeps it out of the codegen ABI rebuild graph. The compiler and object
model both declare the same generated guest versions in their Cargo inputs.
Changing object layouts cannot pull the runtime object model into the backend
just to read the default Python version.

* Reuse the launcher and build-record reader, including its host and request
  identity, output fence, observations of absent providers, publication
  residue and maintenance bound. One record per action binds the actual
  inputs and product. A missing binary can invalidate the link alone.
  A changed input forces validation of its readers. An equal answer cuts off
  propagation. The raw source digest fences publication even when the
  normalized text and reusable code agree.
* Reuse discovery's source admission, module initializer and application
  entry producers, code slots, registry packer, native emission and artifact
  publication. The first executable cell is a closed script with installed
  host Cranelift and runtime inputs. This exercises the same module,
  program and link boundaries as a larger graph. An unresolved import or
  body is a located refusal. Extending that cell requires the front half's
  admitted revision, ordered fragments and provider observations. Never
  resolve an import independently in the driver.
* The first independently reusable code product is the complete application
  object. Split reuse at the existing addressed body and terminal partition
  boundaries as their dependency answers become available. A key needs
  the selected producer, target, codegen policy, callable surface and
  consumed bindings, layouts, effects and body identities. The link reads
  the ordered objects, runtime, launcher policy, linker and target inputs.
  Changing only an output path must not force source lowering. Preserve the
  previous product through failure and recheck inputs before replacement.
* The old slot-02 graph work feeds discovery. Slot-03's typed attribute
  changes belong to IR. Neither supplies a driver. The unmerged Cargo unit
  rows at `72a4093a11` address source builds. They cannot establish installed
  runtime identity. The embedding SDK calls the CLI. The harness measures
  commands. None of those should become another graph owner.
* [The switch](#the-switch-adopted-2026-12-23) deletes the Python request for
  compilation and the backend transport in one change. Runtime planning, link
  orchestration and the Python entry point are residents. They leave with the
  Rust orchestrator, together with their remaining package, SDK and command
  consumers. A development executable proves
  integration only.

The design borrows [Cargo fingerprints](https://doc.rust-lang.org/cargo/reference/build-cache.html)
(MIT or Apache-2.0) for unit boundaries and [Go actions](https://go.dev/src/cmd/go/internal/cache/cache.go)
(BSD-3-Clause) for separating action and output identity. [uv](https://docs.astral.sh/uv/concepts/cache/)
(MIT or Apache-2.0) motivates explicit local dependencies.
[Ninja](https://ninja-build.org/manual.html) (Apache-2.0) shows why unchanged
outputs can stop a rebuild. [Skyframe](https://bazel.build/reference/skyframe)
(Apache-2.0) and [Buck2](https://buck2.build/docs/concepts/architecture/)
(MIT or Apache-2.0) separate dependencies, configured targets and actions.
Use their declared reads and invalidation discipline without adding a build
server. Keep [rustc query validation](https://rustc-dev-guide.rust-lang.org/queries/incremental-compilation-in-detail.html)
(MIT or Apache-2.0) and [Salsa](https://salsa-rs.github.io/salsa/overview.html)
(MIT or Apache-2.0) inside the semantic layer, where a revision can withdraw
facts. [Native Image](https://www.graalvm.org/latest/reference-manual/native-image/basics/)
(GPLv2 with Classpath exception for the community compiler) motivates
entry-driven reachability. Molt retains Python initialization order and
observable mutation. These are design references. No code is imported.

#### First product path and observations

Explicit setup freezes the startup object, host CRT, resolved archives,
runtime callable projection, registry commitments, linker and compiler.
The executable invokes the backend with the captured bytes and the admitted
registry fingerprints. The backend shares source decoding, parse, initializer
lowering, code slots, application entries and Cranelift emission with the
existing compiler. Setup records the generated guest version, tag and release
and the two little-endian registry fingerprints in the installed runtime
manifest. The launcher validates the guest request and forwards the header
bytes. This keeps the compiler ABI and object model out of the launcher’s
dependency graph. The graph check on the repaired Linux build measured
60 workspace crates and a maximum of 30 dependent crates.
[pep440_rs](https://docs.rs/pep440_rs/0.7.3/pep440_rs/) (Apache-2.0 or
BSD-2-Clause) evaluates the project's Python constraint at admission.

A typed command key excludes presentation flags. Project discovery observes
each missing and present selector through the build record's path resolver.
The independent object key excludes output placement, configuration spelling
and linker inputs. One producer holds the object generation through publication.
Waiters revalidate the completed product. Link directly beside the destination
and validate inputs again before durable replacement. A link consumes the
object generation and retains its transitive dependencies. Evicting the object
alone cannot invalidate the executable. A failed compiler cannot replace it.

On Linux GNU AArch64, the first successful end-to-end development batch used
GNU ld. Links occupied 759–804 ms and copying and publishing the binary took
54–489 ms. The selected LLVM 22.1.8 ELF linker and direct output staging
gave the following observations on a subsequent snapshot. Times in ms
include process startup. Each row starts with a fresh compiler cache, a
prepared dev-fast micro image and warm filesystem caches. The ready columns
cover seven subsequent requests. Each executable matched CPython 3.15.2
with `-I -S -B`. Every hit had zero compiles, links, publications and runtime
archive bytes hashed.

| Program | First | Compile | Link | Publish | Ready median | Ready max | Binary bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Single print after edit | 232.081 | 32.448 | 140.481 | 48.531 | 3.918 | 4.914 | 41,847,752 |
| Callable default capture differential | 359.380 | 42.261 | 148.421 | 164.056 | 2.149 | 3.171 | 41,867,888 |

The parent observed child high-water marks of 315,080 and 316,616 KiB on
first builds and 21,616 KiB on both first hits via `wait4`. This includes
the launching harness's fork footprint and does not sum live processes.
Two simultaneous identical requests executed one compile and one link.
A same-size edit with restored mtime changed the result. A missing binary
reused the object. Eviction plus object damage required recompilation.
These observations precede the presentation flag split. Separate snapshots
and filesystem variance preclude attributing a speedup to either change
alone. Both SQLGlot and orders ETL still require admitted import providers.
The named cold and ready cells remain unmeasured on this path.

### Command and source admission

Read the Python-side steps here as history. Under
[the switch](#the-switch-adopted-2026-12-23) no Python consumer is rewired
and no mixed program is extended. The source, provider and publication
contracts still hold.

The native command owns argument parsing, request submission and result
rendering. The build driver owns tool selection, linking and transactional
product publication. The compiler owns source resolution, dependency answers
and ordered IR. A cold in-process build and a resident build use the same
request and produce the same result. A resident command carries one request
and a result. Lowering and codegen use the typed values already in that
operation.

`molt run` submits the same build transaction as `molt build` and consumes its
verified executable or JIT launch bundle. The build record owns reuse and the
input stability fence, including negative provider lookups and the retained
files a JIT launch reads. The command owns guest arguments, launch policy and
rendering. Cutover removes the wrapper's pre-build discovery, post-build
discovery and `.molt-run-cache.json` together. Exercise a source edit, a new
higher-priority provider, and an input changed during compilation through the
ordinary command. Test that a record hit skips discovery and linking, and that
a rejected publication leaves the previous executable intact.

Resolve runtime providers against the target's ordered search paths. Use
Astral's resolver for Python packages and namespace portions after applying
Molt's source, stdlib and native-provider selection. Keep its Salsa database
with the compiler operation and synchronize changed filesystem inputs before
advancing a revision. Admit each resolver context on its first lookup within
the ordered search policy. Scopes with the same ordered roots share one
context. Each importer's lookup records the selected outcome,
including absence. A file read supplies both the raw-byte checksum used for
publication and the normalized syntax key used to share the parse. Validate
replay through the build-record reader. Both discovery and subsequent lowering
consume the retained source and provider identities.

The source capture retains the file's generation from the open descriptor and
its path. The build-record fence can compare the generation and the captured
digest without opening that file a second time. It still validates directory,
listing, and negative lookup rows. Source decoding uses the standard library's
Rust codec registry and generated CPython charmaps. Thus a byte-only edit can
invalidate publication while continuing to share the same syntax tree.

A source request starts from the admitted target policy, entry and build
record. The shared record reader checks the request key, source generations
and positive and negative lookup observations. Source admission can reuse
that proof after the prior executable disappears. The settled request carries
current source captures and positive and negative topology observations into
the existing input ledger. Fence those observations before publishing the
product, including for uncached builds. An edited source advances its current
capture even when the previous record remains available for reusable inputs.
If a higher-priority provider appears during lowering, reject publication and
preserve the previous product. A subsequent build resolves the new provider.

The driver consumes the entry, ordered modules and lowering plan in the
same filesystem result. It verifies that the requested entry owns the
returned slot. A refused entry stops the build before body publication.
The remaining per-source Python import-scan records serve separate readers.
They no longer determine the program graph.

The product record, settled source graph and completed lowering plan have
separate admission checks. A verified product can skip compilation. When the
executable is missing, eligible file and lookup observations still serve source
admission. The plan is reusable when its source policies, inventories and
provider reads still hold. Synchronize invalidated paths and directories in the
operation's resolver before settling a successor. Refresh with a fresh resolver
when the recorded observations cannot establish the changed paths. The existing
input ledger must receive the current source, topology, SDK and native artifact
observations. Use the existing `validate_inputs` publication callback before
committing native and linked Wasm outputs. A failed or superseded revision
keeps the previous admitted result and any published product. The staged owner
keeps its filesystem database and accepted graph across requests in one
workspace in a single session. Normal commands open new connections. Qualify reuse
of accepted compiler inputs and query state across resident connections
against the current workspace, compiler identity, target and search policy.
Request-local publication state stays with the request. An incomplete change
set or a directory replacement starts a fresh filesystem database. A tree
replacement can preserve timestamps while changing previously selected and
absent descendants. Ordinary file edits advance the retained database.
Parsed sources and semantic answers remain eligible for reuse when their
identities still match. A publication fence that detects a missed change
discards the database and retains the last accepted graph for the recovery
build. Record success against the committed output identities.

The pinned ty resolver validates search roots and module names. Its
`resolve_real_module_confident` still lets a partial `py.typed` marker
extend a regular package in runtime mode. CPython's `PathFinder` stops there.
Use one component walk over Ruff's retained directory entries for import
syntax and string requests. A regular package narrows the next component to
its own directory. Only namespace portions accumulate across roots. Record
the paths consulted by this walk for early cutoff (HF-1534). Molt's target
policy supplies the compiled native providers and dynamic import obligations.
The same resolver admits file, module and configured entries against the
request's working directory, safe-path policy and ordered roots. A declared
alias selects the longest matching logical prefix and resolves the remaining
components beneath its declared directory. Include alias coordinates in the
resolver identity even when two directories contain identical source bytes.
Bind retained answers to the importer, source generation and ordered search
context. Admit package ancestors in order and activate their source initializers
even when the requested child is absent. Namespace portions supply the ancestor
without an initializer. Qualify lookup shadowing, namespace portions, case,
package replacement and withdrawal before replacing ordinary build discovery. [Pinned ty resolver](https://github.com/astral-sh/ruff/blob/a7ba68b4919e56b6af949a42b2da38fe4eec67a9/crates/ty_module_resolver/src/resolve.rs#L157-L197)

The hosted resolver uses the admitted ordered roots and the target's provider
policy. The current build derives pre-path source roots from the selected
minor's pinned CPython frozen modules and Molt's runtime and bootstrap providers.
Ordinary Python files follow the admitted root order, with the SDK source root
included by the build. SDK shims for target C modules are searched first when
the SDK supplies them. An absent shim leaves the other roots eligible. The
stdlib coverage matrix records compatibility results. The graph must retain
the negative lookup when an optional SDK provider is absent. Provider
insertion and withdrawal must invalidate the affected import even when the
application source is unchanged.
Protocol 58 uses the distribution's runtime-owned source declarations for
guest lookup. The compiler package grants its initializer. Each fully
qualified guest source grants its own subtree, including sibling libraries.
These are lookup permissions. Only a demand admits a provider. Remove the
distribution directory from automatic project search before deriving SDK
orders. A shared external site-packages root still serves unrelated packages.
A module scope takes precedence over a subtree at the same name, so granting
the initializer never exposes private children. Both scopes enter the
resolver identity. Program packages keep precedence over toolchain sources.

Protected package roots apply to the complete package, including absent
children. A native artifact, runtime-supplied module or target exclusion can
satisfy the existing catalog without opening a source path. For an installed
source, use the selected compiler manifest's member inventory and canonical
compiler source root for the whole revision. Check each selected member
against the same raw capture that feeds the parser. Reject selected files
outside the inventory within that root and reject links in the rooted path.
Admit namespace portions there only for declared member directories. Keep the
existing installed manifest and topology fence at publication. Stable physical
generations keep their captures across edits.
Keep logical module slots stable across byte changes and give a different
native artifact or namespace-portions result its own generation. Check the
current observed providers and byte captures before issuing the build record.
The ordinary pipeline still needs to consume this staged arrangement.

Extend the existing `ProgramRevisionRequest` through `OwnerSession` for the
first ordinary build. The CLI submits the unresolved file, module or
configured selector, its origin, the admitted roots, SDK inventory, fixed
provider catalog and target policy. Rust entry resolution supplies the
logical module name, package context, image scope and filename. The held
revision supplies captures, selected providers, reached initializers, body
selection, runtime registry obligations and the lowering plan.
`_prepare_frontend_stage_state` consumes it through the existing
`_ImportPlan` consumer arm. Pass the held lowering projection to
`_prepare_frontend_analysis` and remove the second
`SyntaxFactsTable.lowering_plan` request and its caller-built source rows.
Validate each reached native artifact with the existing manifest, ABI,
symbol, export and support-source checks.

Ordinary builds consume Rust entry resolution, graph discovery and
dependency scheduling through the held result. Cold and edited builds
must both preserve the same provider and diagnostic contracts.
Qualify Windows host capture and the production
feature set separately from the native and Wasm guest targets.

The resolver and its last admitted graph can transfer together to the next
Rust worker. The worker keeps its mutable evaluation scratch state local.
The graph transfer carries parsed source revisions and settled scan results.
Retain the accepted revision across client connections under the existing
daemon admission policy, keyed by workspace, compiler identity and semantic
target policy. Keep evaluation scratch and a staged publication lease
request-local. Apply the held revision's source and provider fence at the
existing native or Wasm output transaction. Advance the accepted resolver
only after the output commit succeeds and the compiler acknowledges the
same revision. Disconnects, refusals and superseded leases discard the
staged state. A later build-record failure must preserve the earlier
accepted input evidence and report output publication separately.
A Salsa database can retain allocation even after a query is evicted, and its
memory introspection requires exclusive ownership. Measure the retained
workspace under alternating projects and repeated edits before setting the
retention policy. An evicted graph can be rediscovered from the same inputs.

The hosted compiler and build record share a physical source capture.
The compiler consumes that witness without depending on the record format.
Discovery and IR share a dependency-free Python string carrier, and the
compiler and runtime share the codec registry. The hosted compiler's feature
closure excludes the guest runtime, stdlib text intrinsics and deflate. Building
the entire workspace with all features unifies Astral's archive reader with
the runtime's deflate feature. The dependency audit records that aggregate
zlib-rs cone separately from the hosted compiler's selected Cargo closure.

Lowering inventory consumes the admitted graph and the same Rust source view
used by syntax facts. It includes dormant definitions that can be lowered,
while execution discovery follows initialized and activated source. Rust
schedules components dependency-first and computes a transitive premise
closure once per component. Consumers share a closure for the modules in a
cycle. An admitted namespace or native artifact can satisfy a dependency
without gaining a source-lowering job. Provider queries carry the source and
resolver generation once per row. They preserve unresolved runtime execution
and export requirements independently of the source dependency edges. The
execution fixed point and emission readiness are separate conditions on the
same revision. Before emission, settle the provider queries needed by the
selected bodies against that revision. Keep inactive definitions and genuine
runtime import obligations explicit so an inventory read does not activate a
module initializer.

The hosted filesystem route resolves those lowering queries without
scheduling an initializer. The last completed plan keeps the import inventories
that produced it. An unresolved successor can update the per-module inventory
cache, but reuse checks the completed plan's own inventories and catalog reads.
The first schedule consumer builds the components, so intermediate provider
queries avoid component analysis.

The ordinary build now asks that Rust owner for the dependency schedule and
closures and passes those closures to lowering and backend IR assembly. It
removes the separate Python inventory, SCC scheduler and transitive closure
solver from that path. The staged route opens and verifies the source before
offering a decode or parse rejection to its diagnostic producer. A decode
failure preserves the raw bytes, while the parser supplies the text it consumed.
The retained diagnostic binds its class, arguments and attribute overrides to
the physical generation, logical filename, target and diagnostic authority.
Text admitted by that authority also binds its reuse to the authority and
logical filename. A request for a different parsed view uses the captured-source
path to acquire it.
An entry refusal is fenced before it can be reported. A dotted module entry
admits its package ancestors before selecting the child. A codec unavailable
in Rust is an admission gap. It does not establish a Python syntax error.
The public driver resolves and parses the entry before admitting a native or
Wasm runtime coordinate. Each valid request still checks runtime readiness.
The ordinary driver must supply the exact diagnostic producer, admit valid
source in an unsupported codec from the held bytes, and use the entry error
before admitting the emission toolchain. A refused import
supplies the existing guest error stub and stops lookups of children beneath a
refused package. I/O failures, replaced captures and SDK digest mismatches
fail the build input check. Ordinary builds no longer run Python graph
discovery, augmentation or whole-graph replay. The `discover_program`
response includes the lowering plan. Compare its ordered provider and graph
decisions with the target oracle on cold and edited builds. Keep the eligible
product-hit control and force an edit through
the resident compiler to distinguish graph reuse from skipping the compiler
entirely. Until the switch the remaining Python body lowerers consume the
settled result. The switch removes them together. Verify that with tripwires at the replaced
IR assembly and body transport entrypoints. Treat refused imports as provider
identities carrying the original diagnostics. They have no source-lowering
job and raise in the guest when imported. Resolve the entry before admitting
the emission toolchain so that invalid source keeps its source diagnostic.
Attribute startup, source refresh, changed semantic queries, codegen, link and
publication to the owner that performed them. Track retained state and repeated
provider work at the publication fence. Compare installed-command builds at
matching target, profile and cache conditions. Require Cranelift, LLVM and
linked Wasm guest equivalence with CPython, a retained and fresh comparison,
and a held-out application. The command can render additional output from the
same compiler result.

### One syntax authority for build and run (HF-1416)

**Decision.** The pinned `Grammar/python.gram` of each target minor is the
authority for Python syntax. A generator reads it and emits one parser per
minor, in Rust. That parser, a CPython-equal tokenizer, Molt's `Tree`, the
symbol table and the code-generation refusals live in one small crate
(working name `molt-python-syntax`). The runtime links only that crate for
syntax. `rustpython-parser` leaves with its last reader.

| Part | Role |
| --- | --- |
| Pinned grammar, per minor | The authority: verdict, tree, error words, error positions |
| Generated parser and tokenizer | The only parser a program links. The build calls it when Ruff refuses |
| Ruff parser | The build's fast acceptor and tree source. Checked, never trusted for words |

A first design (2d70c8d864, dropped) kept Ruff as the authority and added a
"small recogniser" for CPython's words. A fresh critic ruled it unsound
(`one_syntax_authority_critic_20261224`): the `invalid_` rules reach 238 of
the 244 grammar rules, the generic error needs the first pass, the target
helpers need a tree, and the paren rules need tokenizer state. So the
recogniser was a second full parser. This section replaces that design.

**Readers of the old parser (census, 9ab9947d76).** Three Rust files read
`rustpython_parser`:

| Reader | Caller | Change |
| --- | --- | --- |
| `builtins/ast.rs` (1,478 lines, five intrinsics, feature `stdlib_ast`) and two `codeop` intrinsics | None. No `src/molt/stdlib/ast.py` or `codeop.py` exists; the pinned `Lib` files call `compile` | Slice 0: deleted |
| `compile_codeop.rs`, `molt_compile_builtin`: parse, then hand-written scope checks. Raises the crate's own words with no position | `compile`; the callable table names it for every program | Slice 3 |
| `ops_sys_traceback.rs:414` and `:2007`, caret anchors | Every uncaught exception | Slice 1 for code the build made; slice 3 for a table the program made |

`vendor/rustpython-parser` (3.3 MB) has no build reader. Twelve crates reach
the runtime only through the old parser. `scan_tokens`, a second token
authority of 236 lines with ASCII names only, had no caller. It is deleted:
`Lexer` in `molt-stdlib-text/src/tokenize.rs` serves `_tokenize.TokenizerIter`,
and slice 3 reads the same lexer. It is written and not yet run:
`tests/differential/stdlib/_tokenize_random_sources.py` compares it with CPython
on 120,000 cases.

**What CPython does (read from 3.12.11 `Parser/`).** The design must copy
this order, because the fields depend on it.

1. Decode: BOM, PEP 263 cookie, null bytes. Errors here have their own
   position forms (below).
2. Pass one: the grammar without `invalid_` alternatives. The tokenizer runs
   on demand and can raise.
3. On failure, pass two: the same grammar with `invalid_` alternatives. A
   rule raises with a typed position and stops the parse.
4. If no rule raised: `invalid syntax` at the last token that *pass one*
   read (`pegen.c:939-945`).
5. After a parser error, the tokenizer scans the rest of the text. A
   tokenizer error there can replace the parser error
   (`pegen_errors.c:154-197`).
6. Then the compiler: `__future__`, symbol table, code generation.

**The experiment (critic's edit 11, 2026-12-24).** I built the generator
and a table-driven parser as a scratch probe. The numbers below are for
the 3.12.11 grammar; the table after them covers the four pinned grammars.

- *Generator.* 408 lines of Python. It reads the grammar with pegen's own
  reader and emits flat tables: 244 rules become 593 after flattening,
  1,031 alternatives, 2,049 items, 97 token types.
- *Parser.* 632 lines of Rust, one interpreter for every rule: memo, left
  recursion as pegen grows it, cut, lookahead, forced tokens, two passes.
- *Raise sites.* The grammar has 119. The generator typed 110 from the
  grammar text alone, with 9 position forms (last token, one node, a range
  of two nodes, from a node to the end, next token, three invalid-target
  walks, the arguments error), 4 operand kinds and 3 conditions. The other
  9 sites need 5 more forms: a message chosen by node kind (2 sites), the
  first or last item of a sequence (4), the walk for a generator
  expression without parentheses (1), a version check (1), explicit
  numbers (1). The generator names them and refuses. It never guesses.
  "Typed" here means that the generator read the action into a typed
  form. It does not mean the form is proven: the differential below fired
  7 of the 50 `invalid_` rules.
- *Tree actions.* 265 actions build values: 162 call 73 `_PyAST_*`
  constructors and 103 call 34 `_PyPegen_*` helpers. The probe built an
  untyped node for each. It did not emit `Tree`.
- *Differential.* 83 programs (43 `eval`, 40 `exec`) against CPython
  3.12.16 with `PyCF_ONLY_AST`, compared on class, `msg`, `lineno`,
  `offset`, `end_lineno`, `end_offset` and `text`. 74 are equal: 21
  accepted, 17 generic `invalid syntax`, 36 specific errors from 7
  `invalid_` rules. 9 differ, in two named classes: 4 need the tokenizer's
  bracket stack (`'(' was never closed`, `unmatched ')'`), 5 stop at sites
  the generator had already refused. No site the generator typed gave a
  wrong field.
- *Size.* Linked for macOS arm64 at `-O`, against a baseline with the same
  standard-library use: 18,132 bytes of code and 77,424 bytes of constant
  data. About 96 KB for the 3.12 tables and the interpreter. That number
  leaves out the real tokenizer, the `Tree` actions, the symbol table and
  the code-generation walk, so it says nothing yet about what hello will
  link. The old parser costs 607 KB (384,104 bytes of `.text` and a
  223 KB table, `discovery_value_flow.md`).
- *Speed and memory.* A 1.04 MB text of 20,000 statements: 1.36 s and
  228 MB peak. CPython 3.12.16 on the same text: 0.42 to 0.48 s and 428 MB
  peak with `PyCF_ONLY_AST`, 463 MB to a code object. The two are not
  matched. The probe skips real tokenizing and builds no `Tree`; CPython's
  number includes its `ast` objects. The probe is untuned (a hash-map
  memo, one vector per alternative).

The same generator then read the four pinned grammars, and the same 83
programs ran against each minor's own CPython:

| Pinned grammar | Rules | `invalid_` rules | Raise sites | Typed from text | Refused | Tree helpers | Table bytes | Equal of 83 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| v3.12.16 | 244 | 50 | 119 | 110 | 9 | 34 | 45,130 | 74 |
| v3.13.18 | 250 | 54 | 126 | 116 | 10 | 34 | 46,117 | 74 |
| v3.14.10 | 269 | 63 | 151 | 138 | 13 | 38 | 50,230 | 74 |
| v3.15.2 | 278 | 69 | 170 | 156 | 14 | 38 | 52,317 | 60 |

Raise sites grow by 43% from 3.12 to 3.15. The refused sites grow from 9
to 14. They need one new condition (two adjacent tokens, 3.13) and one new
raising helper (3.15); the position forms stay at 14. Every difference on
every minor is in the two named classes. The
3.15 count is lower because 3.15 moved the missing-comma error into a C
helper, `_PyPegen_raise_error_for_missing_comma`, whose text is not
pinned; 19 programs stop at that refused site.

The first 3.15 run gave 10 wrong answers. The probe had read that helper
as a tree helper, because its name is not a raise macro. The probe still
decides by the name (`_PyPegen_raise_`); that is its defect, and the
generator must not copy it.

**Helper records.** A helper's behaviour never comes from its name, and
one kind per helper is not enough. In 3.12, helpers that build a value
also raise: `ensure_real` and `ensure_imaginary`
(`action_helpers.c:785-798`), `formatted_value` (1357),
`concatenate_strings` (1448) and `check_fstring_conversion` (905).
`check_barry_as_flufl` is a condition that raises (867). A helper can also
change its body between minors under the same name. So the generator
keeps one record per (helper, minor, hash of the C body):

- a *set* of effects: builds, raises, warns, tests;
- "raises" and "warns" are derived, not written. The generator walks the
  calls of the pinned C text from the helper to the sinks. The raise
  sinks are the raise macros of `pegen.h`, `_PyPegen_raise_error` and its
  siblings, and the direct `PyErr_*` setters (`pegen.c:575`,
  `string_parser.c:283`). The warn sinks are the warning entries;
- the Rust body is a hand port. The record binds it to one hash over the
  C body *and the bodies of everything it calls inside the pinned parser
  C*, because helpers call static functions
  (`_PyPegen_decode_fstring_part`, `action_helpers.c:1162`) and a changed
  callee must move the hash.

*The C reader* is one function of the generator. It splits each pinned
file into function and macro definitions and lists the names each body
calls. It does not preprocess and does not type-check. It refuses a file
it cannot split and a call through a pointer inside the parser C, so a
missed edge cannot pass in silence.

*What refuses the build of a minor's table:* a recorded body whose hash
moved; a derived effect that the port does not declare; and a helper
with no record that builds a value, tests a condition or warns. A helper
with no record is allowed in one place only: as the whole action of an
`invalid_` alternative, where its only use is to raise. That site is
then an untyped raise site, counted as below. The 3.15 missing-comma
helper is such a site until its C text is pinned. This is a set of typed
bodies with a proof obligation each. It is not a list of cases keyed on
names.

**An untyped site at run time.** A table may ship while some raise sites
have no typed form yet. Such a site is never silent. When the second pass
reaches it, the parse stops, and the parser then takes CPython's whole
path for "no rule named the error" (`pegen_errors.c:417-447`): the
unclosed-bracket and end-of-text errors, `IndentationError` for an
unexpected indent or unindent, the generic `invalid syntax` at the last
token of pass one, and the tokenizer re-scan that can replace the error.
The design claims one thing there: the verdict. The text is refused, as
CPython refuses it, because pass one already failed. The class, the
words and the position can all differ. A conditional site may not raise
at all in CPython, and then a later rule names the error. The refusal
carries `SyntaxRule::Untyped(site)`. The generator prints the count of
untyped sites per minor, the differential counts each one red by site,
and HF-1416 stays open while the count is above zero.

*The alternative, by reading:* compile CPython's own parser. Hand-written
C: 7,216 lines (`tokenizer.c` 2,961, `action_helpers.c` 1,618, `pegen.c`
1,045, `pegen_errors.c` 452, the rest small). Generated C: `parser.c`
41,930 lines and `Python-ast.c` 13,225 lines, per minor. `Parser/` uses
202 C-API names outside its own. Molt's C ABI names 128 of them. 74 are
absent, and 45 of the 202 are private (`_PyUnicodeWriter_*`,
`_PyUnicode_ScanIdentifier`, `_PyBytes_DecodeEscape2`, interning, config).
It also needs `pyarena.c`, and it yields CPython's `mod_ty`, not `Tree`.
Every program that reaches `compile` would link the C ABI bridge.

| Option | Measured or read | Dies if |
| --- | --- | --- |
| Generated Rust, table form (chosen) | 96 KB without tokenizer and `Tree`, 14 position forms, 4 conditions, 34 to 38 tree helpers, 0 private names | After the tokenizer port, the mutation differential keeps a red raise site with no general fix. Or the bar below fails after a dense memo and an arena |
| CPython `Parser/*.c` (fallback, and the oracle either way) | 74 absent C-API names, arena, `Python-ast.c`, a tree conversion | A program with `compile` and no C extension links more bytes than the Rust option. Or `wasm32-unknown-unknown` cannot host the tokenizer's C library use |

*The bar.* CPython is the floor. With the real tokenizer and `Tree`, the
parser takes no more time than CPython's parser on every pinned `Lib`
source, and no more peak memory than CPython's `compile` on the same text.
The probe's 228 MB for 1 MB of text is about 440 bytes per token; a dense
memo and an arena for nodes are the first two fixes. The table form
stays. Direct code per rule, generated from the same tables, comes only
if those two fixes miss the bar. Size and speed are measured again after
the tokenizer and after `Tree`; the numbers above are not carried forward.

One interpreter serves the four tables. The minors still differ in more
than data: helper bodies and tokenizer rules differ too, so each minor has
its own helper records and its own tokenizer differences.

**The entry.**

```
admit_text(input: Str | Bytes, mode: Exec | Eval | Single | FuncType,
           flags: CompileFlags, grammar: &'static Grammar)
    -> Result<Admitted { tree, symbols, warnings }, SyntaxRefusal>

SyntaxRefusal { class:    Syntax | Indentation | Tab | IncompleteInput,
                rule:     SyntaxRule,     // closed enum, one variant per raise site
                operands: typed,          // a name, a token text, a line number
                position: PositionForm,   // closed enum, below
                metadata: Option<..> }    // SyntaxError._metadata, 3.15
```

`render` is the only place that makes words and numbers. No caller formats
a message. The entry returns every layer's error, the symbol table's
included. Today `ProgramSyntax::admit` returns `Ok` when the symbol table
failed (`program.rs:192-220`); that is fixed here, not kept.

*Position forms.* One `TextRange` cannot give CPython's numbers. The critic
ran 3.15.2: an unclosed `(` ends at 1:0; a `TabError` has offset 1 and end
0; a bad unindent has end -1; `eval('1 +')` has offset 0; an unknown
encoding has line 0, offset -1 and no text; a null byte has no location.
So `PositionForm` is a closed enum. The generator reads the grammar's
forms from the raise macro (9 seen, 5 more named above). The tokenizer and
decode errors each carry one of a few more forms, written from the pinned
C text.

*Input.* `Str` with a lone surrogate raises `UnicodeEncodeError`, as
CPython. `Bytes` takes the BOM and the coding cookie through
`molt_python_codec::source_encoding::detect_source_encoding`, which exists.

*Flags.* `CompileFlags` is a typed set: `only_ast`, `allow_incomplete_input`,
`dont_imply_dedent`, `type_comments`, `ignore_cookie`, the `__future__`
set, `optimize`, `feature_version`, and the live integer digit limit
(`sys.get_int_max_str_digits()`). Without `dont_inherit`, `compile` adds
the calling code object's future flags, a build constant per code object.
`feature_version` feeds the grammar's `CHECK_VERSION` sites.
`allow_incomplete_input` with the tokenizer at end of text gives
`IncompleteInput` (`_IncompleteInputError` from 3.13); `codeop` depends on
it.

*Warnings.* `SyntaxWarning` and `DeprecationWarning` sites are typed rules
with positions, returned in `warnings`. The runtime sends them through
`warnings`. If the filter raises, the caller raises `SyntaxError` with that
rule's words and position, as CPython does.

*Limits.* The tokenizer refuses 200 nested parentheses and 100 indent
levels. The number action refuses a decimal integer over the digit limit.
The parser has a depth limit and raises CPython's `MemoryError` at it. In
3.12 pegen counts one level per rule function (6,000; 4,000 on WASI). The
probe's flattening gives 593 rules, which is not pegen's count, and the
critic recalls that 3.14 also checks the C stack. The limit and the
place of the count live in pegen's C generator
(`Tools/peg_generator/pegen/c_generator.py:41-43,376` in 3.12), so the
depth rule of each minor is read from that pinned file, and it is
unverified until then. The acceptance holds one program at the
limit and one past it, per minor. The interpreter holds its own stack, so
the limit does not depend on the machine stack (WASM).

The build needs three of these limits before Ruff, because Ruff has none
and recurses without a bound (`stacker` is off). `admission.rs` owns all
three as new parse-time rules beside its six: a counter of open brackets
and a counter of indent levels over Ruff's tokens, and the digit count of
each decimal integer token against CPython's default of 4,300. Each
refuses with the generated parser's typed rule, so the words have one
source.

**Build and run.** The build parses with Ruff. When Ruff refuses, the
build calls the generated parser for the target minor. If that parser
refuses too, its typed refusal is the diagnostic. If it accepts, the build
reports `SyntaxDisagreement`, a typed internal error that names both
answers. It never reports a false `invalid syntax`. The other direction,
Ruff accepts and CPython refuses, is closed by proof and not by a second
parse: the acceptance differential runs both parsers on the pinned
corpora and the mutation set, per minor. The run side calls `admit_text`
from `compile` and from the evaluated-text miss path (HF-1408). w6 owns
that path's logic; this design gives it the entry and the typed error.

**Crate graph.** Before: `molt-runtime -> rustpython-parser 0.4`, and
`molt-backend -> molt-discovery -> ruff_python_parser`. After:
`molt-runtime -> molt-python-syntax <- molt-discovery -> ruff_python_parser`.
The runtime does not depend on `molt-discovery`: that would make the
closed-world solver (15,003 lines) a build input of the runtime. The new
crate takes `tree.rs` (925 lines), `symtable.rs` (2,979), the
code-generation walk, the tokenizer, the interpreter and the tables. Its
dependencies are `molt-python-text`, `molt-python-codec`, `molt-obj-model`
and `num-bigint`, all in the lock file. `tree.rs` reads five enums from
`ruff_python_ast` today; they become the crate's own closed enums, so no
Ruff crate reaches a program. `lower.rs` (Ruff tree to `Tree`) and
`admission.rs` stay in `molt-discovery`.

**Target version.** The minor is a constant of the program build. Each
minor's table is one static. The backend emits a reference to the one
table of the program's minor, and `admit_text` takes it as an argument.
The linker drops the other three. Proof: the symbol list of a linked
program holds one grammar table. The build tool links all four.

**What a program links, stated plainly.** Today every program links the
old parser: 607 KB. Four edges hold a parser in a program:

| Edge | Holds a parser in | Removed by |
| --- | --- | --- |
| The callable table names `molt_compile_builtin` for every program (`runtime_callables_generated.rs:5199,5781` at 9ab9947d76) | Every program | Slice 5: the row is emitted only when the image reaches `compile` |
| Pinned `zipimport.py` calls `compile` (3.12:629, 3.15:765). `test_compile_is_a_core_builtin` records that a gate here moved every such program to the full tier | Every program that keeps `zipimport` | HF-1492: the image proves no zip archive is on its sealed path |
| The runtime caret reader parses a line at traceback time | Every program | Slice 1: the compiler writes the anchor beside each position row |
| Pinned `traceback.py` calls `ast.parse` (3.12:593; 3.15:762, 889) and `codeop.compile_command` (3.15:1458, 1507). `logging`, `threading` and `asyncio` import it | A logging program | HF-1493: build facts for what `traceback.py` computes, or a proof that the image ships no source lines |

So after slice 3 hello links one parser in place of 607 KB. Its size is
not known: the probe measured no tokenizer, no `Tree` and no symbol table,
so I give no estimate. Hello links no parser only after slice 5 and
HF-1492 both land. A logging program keeps the parser until HF-1493 lands.
The acceptance of each slice is measured bytes of hello and of a `compile`
program, before and after.

**The `ast` module.** `compile` with `PyCF_ONLY_AST` must return `_ast`
node objects. Molt's `_ast` provider (`src/molt/stdlib/_ast.py`) names 17
of CPython 3.15's 130 public names (HF-1289) and imports them back from
`ast`, a cycle with the pinned `Lib/ast.py` (HF-1336). Those two rows own
the node objects. This design gives them their source: the grammar
actions already name each `_PyAST_*` constructor, so the node objects can
come from the same generated actions and the pinned `Parser/Python.asdl`.

**Pins.** The grammar is already pinned on main, with no fetch.
`config/cpython_stdlib_snapshot.json` holds the full text of
`Grammar/python.gram`, `Grammar/Tokens` and `Parser/Python.asdl` for the
four pinned releases, each with its Git blob id and SHA-256 (roles
`grammar`, `token_grammar`, `ast_schema`;
`tools/gen_stdlib_module_union.py:100-108`). I recomputed the four grammar
blob ids; they match. `gen_token_metadata.py` already reads the
`token_grammar` role. The parser generator reads the `grammar` role the
same way. It is the first reader of that role.

Two more things are pinned by lane `lane/pinned-parser-sources`. The
owner approved the fetch of both on 2026-12-24, through the opt-in `molt
setup --install-stdlib-sources`, at the pinned revision of each minor,
with a hash check. Nobody runs a fetch before the command and its hash
rows are on main. `parser.c` and `Python-ast.c` are not approved and not
asked for, and the path rule refuses them.

First, the hand-written parser C of each minor, as reference text that
is never compiled: `action_helpers.c`, `pegen.c`, `pegen_errors.c`,
`string_parser.c`, `pegen.h`, the tokenizer sources, and
`Tools/peg_generator/pegen/c_generator.py` for the depth rule. `pegen.h`
defines the raise macros, and so the position forms (3.12: lines
177-228). The tokenizer port, the helper records and the depth rule are
derived from this text, and the 3.15 missing-comma helper shows why.
Second, five `Lib/test` files per minor: `test_syntax`,
`test_exceptions`, `test_fstring`, `test_tokenize` and `test_codeop`.

- *Where the pins are.* Not in the snapshot, which holds full text: that
  would put 60,000 to 70,000 lines of CPython in the repository. The
  rows are hashes in `config/cpython_stdlib_members.json`, in the one
  list that already holds `Include` and `Modules` (`pinned_sources`),
  and `molt setup` fetches the files into the store. The first version
  of this paragraph said new roles in the snapshot; the integrator ruled
  the members pins.
- *Each row carries a typed use*: `build`, `reference` or `test_input`.
  One path rule for each use admits a row. A build reads only `build`
  rows, and only they enter its keys: the other rows are projected into
  a module that no frontend producer imports. Each use has its own
  directory, so a build root never holds a reference or a test file.
  There is no second store and no second list. The owning text is
  "Where the sources are" in
  `docs/spec/areas/compat/plans/stdlib_source/design.md`.
- *The tokenizer files are rows, one for each file.* 3.12.16 has
  `Parser/tokenizer.c` and `tokenizer.h`. 3.15.2 has six files in
  `Parser/lexer/` and seven in `Parser/tokenizer/`. I read both in the
  pinned clones. 3.13 and 3.14 are not on this machine, so I did not
  verify in which minor the split happened.
- *Rows on the lane*: 13 for 3.12.16 (601,724 bytes) and 24 for 3.15.2
  (724,490 bytes), from the local pinned clones. The rows of 3.13.18 and
  3.14.10 are the integrator's: they need the pinned tags.
- *The helper records are a committed generated projection*: (helper,
  minor, hash over the body and its callees, effect set). Their
  generator's check reads the pinned C text, so it runs where the store
  holds the `reference` files. No host holds them yet: nothing has been
  fetched. The landing host must hold them before that check joins a
  gate. Elsewhere it
  reports a typed `input absent` with the setup command, and never
  passes without reading. The table generator's check needs only
  `python.gram` and the committed records, so it runs offline on every
  machine.

The generator carries its own reader for the grammar's meta-syntax. The
probe used pegen's reader from an untracked 3.12.11 tree. That reader read
all four pinned grammars, so the meta-syntax did not change from 3.12 to
3.15.

**Alternatives.**

- *Ruff plus a recogniser for the words.* A second full parser, and Ruff
  in every program. Rejected by the critic's count.
- *A table from Ruff's error kinds to CPython's messages.* I measured the
  bound on Ruff's own invalid corpus (384 files; CPython 3.15.2 refuses
  352): the best table gives 283 of 352 (80%). Rejected.
- *Emit one Rust function per rule,* as pegen emits C. Faster, but four
  parsers of code in place of four tables of data. It comes only if a
  dense memo and an arena miss the bar, and then from the same tables.
- *Compile CPython's `Parser/*.c`.* The fallback, costed above.
- *Upgrade `rustpython-parser`.* Unmaintained; stops at 3.11. Rejected.
- *Call the build compiler at run time.* Excluded by contract 0216.

**Slices and acceptance.** The oracle for every row is the CPython of the
target minor. Red rows are counted per raise site, not per program.

| Slice | Work removed or made true | Acceptance |
| --- | --- | --- |
| 0 | The dead readers: `builtins/ast.rs`, seven intrinsics, `stdlib_ast`. Lane `lane/dead-ast-intrinsics`, 21aff651ce | `cargo check` per tier and generators pass (done); the landing gates run the gate tests |
| 1 | Build-time caret anchors (below). Seven dead traceback intrinsics and their entry shapes leave. The two parse sites in `ops_sys_traceback.rs` stop parsing the line of a frame whose code the build made. No fetch, no new parser | Traceback differentials unchanged on 3.12 to 3.15, plus a position that spans lines; no frame of build-made code reaches a parser at traceback time (a counter proves it); hello bytes and startup instructions before and after (no shrink expected: `compile` holds the parser) |
| 2 | Pin rows with a typed use for the parser C text and the five `Lib/test` files (owner's yes; lane `lane/pinned-parser-sources`). The tokenizer: written under HF-1336, not yet run, as `Lexer` in `molt-stdlib-text/src/tokenize.rs`; `tokenize` reads it and `scan_tokens` is gone. The pins stay open | Token stream (type, start, end, line) equal to CPython on every pinned `Lib` source, per minor; pinned `test_tokenize`; tokenizer errors equal on the mutation set; time and peak memory against CPython's tokenizer |
| 3 | Generator, interpreter, `Tree` actions, helper records, typed refusal, limits, flags, warnings. `Tree`, symbol table and code-generation walk move in. `compile`, the HF-1408 miss path and the program-built traceback summaries call it. `rustpython-parser`, 12 crates and `vendor/rustpython-parser` leave | `Tree` equal to Ruff's lowered `Tree` on every pinned `Lib` source. Mutation differential: delete, insert and swap one token over pinned `Lib`, all fields. Pinned `test_syntax`, `test_exceptions`, `test_fstring`, `test_codeop`; Ruff's invalid corpus. Every raise site fires at least once; untyped sites counted. The bar: time and peak memory at or under CPython's. Size measured again. Hello bytes do not grow. One grammar symbol in a linked program |
| 4 | The build takes refusal words from the generated parser; `SyntaxDisagreement`; three limits in `admission.rs` | The driver sends no `SyntaxDiagnostic` from host CPython. 201 parentheses, 101 indents and a 5,000-digit integer refuse at build as CPython refuses |
| 5 | The `compile` row of the callable table only when the image reaches `compile` | With HF-1492: hello links no grammar table |

*Slice 1, build-time caret anchors.* `traceback.py` finds, inside the
position of a frame, the operator of a binary operation or the brackets of
a subscript, and from 3.13 the parentheses of a call. It also drops the
carets for a call that is the whole right side of an assignment or a
`return`. The runtime does the same today by parsing the source line at
traceback time, in `traceback_caret_anchor` and
`traceback_summary_caret_plan`.

*The trace (read on main 3157ef7c16, nothing run).*

- **One reader.** Both parse sites are in
  `traceback_payload_frame_source_lines_for_target` (lines 2093 and
  2137), under `traceback_payload_format_frame`. Five entries reach it:
  the printer of an uncaught exception (`exception_payload.rs:592`), the
  default `sys.excepthook` and the default `sys.unraisablehook` (both
  through `sys.py:464`, intrinsic `molt_traceback_format_exception`), the
  two WASM hosts (`molt_traceback_format_exc`) and, of the C API,
  `PyTraceBack_Print` alone (`print_c_traceback`).
- **Two places drop the facts the printer needs.** The first entry takes
  the top frame from `frame_stack_top_info`, which returns two strings
  and three numbers (`frames.rs:876-899`): no code object and no row.
  `TracebackPayloadFrame` holds text and numbers too. Both must carry
  the code object and the row (`LocationId`) as typed values, or the
  printer cannot find a record.
- **Seven dead intrinsics.** `molt_traceback_payload`,
  `_exception_chain_payload`, `_format_exception_only`, `_format_tb`,
  `_format_stack`, `_extract_tb` and `_exception_suppress_context` have no
  caller. They served Molt's own `traceback.py`, which the pinned
  `Lib/traceback.py` replaced (HF-902). With them goes the frame source
  that takes text from the program: tuples, lists and mappings read by
  `traceback_payload_from_entries`. A program could still reach it in
  one way, by passing such a list as the traceback to `sys.excepthook`.
  CPython reads no frame from such an argument: it prints the
  exception's own traceback (step A, 6787141ae9).
- **One frame source carries columns.** The lazy payload chain holds a
  code object and a location index, and reads line and columns from the
  code's own table (`frames/locations.rs`). A real traceback object and a
  frame chain give columns of -1, so they print no carets and never reach
  a parser (the second defect of HF-902).
- **The table is CPython's `co_linetable` format** and a program can read
  it. So the anchor cannot go into those bytes. It needs its own table
  with the same row index.
- **Three constructors, two writers.** A code object gets its table from
  `FunctionInitCompiled`, `NamespaceCodeCompiled` or `CodeNew`. The Rust
  lowering writes it in `FrameLocations::code_table`
  (`source_bodies/publication.rs`, five call sites). The frozen Python
  lowering writes it in `frame_locations.py`. Both are live until the
  hard switch.
- **The Rust lowering holds no text when it writes the table.** It holds
  the canonical tree. The text is last seen in `ProgramSyntax::parse`.
- **A defect on the way (HF-1496).** The lazy chain drops the end line: it reads
  one line and sets the end line to the first (`ops_sys_traceback.rs`
  1550-1561; `traceback_payload_position` returns three of the four
  numbers). On 3.13 and later CPython prints every line of the span; on
  3.12 it underlines the first line to its end. Molt puts the last
  line's end column on the first line. I found it by reading Molt and by
  running CPython 3.12, 3.13 and 3.15 on a five-line program; I ran no
  Molt program.

*The design.* The anchor is a function of three inputs: the text of the
lines of the row, the row, and the minor. That is CPython's own
definition, because `traceback.py` parses the text between the columns.
On 3.13 and later the text is first stripped on the right, line by line,
and dedented. So the build runs that function once for each row and
writes the result. A rule keyed on the kind of the tree node is not
equal: the position of a match pattern such as `Point(x=1)` or `1 | 2`
parses as a call or a binary operation.

- *One function*, in Rust, with Ruff's parser: text, row and minor in;
  a record or nothing out. It is the present runtime function moved to
  the build. The build never runs `traceback.py`: that would be a
  crossing into Python. `traceback.py` on each pinned minor is the
  oracle of the differential.
- *Most rows need no parse.* An anchor needs a binary operator, a `[` or
  a `(` in the text of the row, and so does the rule that hides the
  carets (it matches a call). A row whose text has none of them gets no
  record, by a test on the text and not on the kind of a node. The
  critic ran CPython 3.15.2 over 152 top-level `Lib` files (4.9 MB):
  271,366 distinct positions; 198,443 (73%) have no such character;
  40,107 (15%) have an anchor. CPython's own anchor function took 1.6 s
  for all of them. Molt's row counts and Ruff's parse time are not
  measured.
- *One writer*: `FrameLocations` in `source_bodies/publication.rs`, the
  type that already writes the table from the same typed rows. Its
  inputs are the text, the rows and the minor, and nothing else. The
  text comes from the admitted source revision: `ProgramSource` is built
  from the text (`source_text`, checked against the syntax key) and
  drops it today; the slice makes it keep it.
- *What the writer does not cover, and why.* I looked for one later
  point that serves both lowerings and found none with a typed link to
  the text. A compile job receives function bodies addressed by content
  digest (`AddressedProgram`), with no source revision. The only path
  from such a body to its text is the file name inside the declaration
  bytes, which is a spelled identity and an undeclared read. The frozen
  Python serializer also writes the table for bodies that Rust lowered,
  when it publishes the module (`frame_locations.py`, `source_frames`).
  So three cases exist today: Rust lowers and publishes the module (the
  writer covers it); Rust lowers a body and Python publishes it; Python
  does both. By the integrator's rule the last two are not built: their
  frames have no record and keep the run-time parse until the hard
  switch deletes that lowering. No line changes in the frozen Python. I
  did not measure how many code objects of a real program fall in each
  case.
- *One printer*. It reads the record and parses nothing. The end line
  travels with the frame, which also closes HF-1496.

*The carrier.* Two forms can hold the records.

| | A field of the code object | Image data keyed by the code slot |
| --- | --- | --- |
| What it is | An owned `bytes` beside `co_linetable`, set at construction | Read-only data of the program: one index entry for each code slot, one records object for each code symbol |
| Bytes for each code object | 8 in the object, plus one `bytes` object (header and records) on the heap | 0 on the heap; one pointer in the index and the records in read-only data |
| At code construction | One more constant made and one more argument for each of the three constructors | Nothing |
| At startup | The cost above for every code object the program makes, used or not | No instruction of the program |
| Runtime ABI | A new payload field (`runtime_abi.toml`, generated layouts), three constructor signatures, `replace`, every backend | One read-only symbol; the code object does not change |
| At print time | One load | One load through the slot index |

The image data is the design. The critic's pass agrees (record
`caret_anchor_carrier_critic_20261224.md`). The records are immutable
whole-program facts and only the printer reads them, on a cold path. A
code object that the build made already carries its typed identity: the
program's dense code slot (`code_frame_slot_id`, set by `CodeSlotSet`;
the application entry sizes the table with `CodeSlotsInit`).

- *One records object for each code symbol.* The module's object defines
  it, named from the code symbol, with no slot number in it. So a cached
  object stays valid across programs, the reuse key stays with the owner
  of the code, and a function that leaves the program takes its records
  with it. One blob for each module would keep the records of removed
  functions.
- *Sparse records.* The object lists only the rows that have a record,
  in row order. On the critic's count that is about 100 KB for the 152
  files, against about 350 KB for one record for every row; the position
  tables of the same files are 958 KB. A record is: the distance from
  the previous recorded row, one kind byte, one offset. The kind says
  binary operator of one character, binary operator of two characters,
  subscript or call, and carries the bit that hides the carets. The one
  offset is the left end. The right end follows from the kind: the end
  of the operator, or the end of the segment for a bracket. In all
  33,694 bracket anchors of the count the right end is the end of the
  segment. The build checks that for every record. Where it does not
  hold, the build writes the full form, marked in the kind byte, with
  both offsets. The short form is never written for a row it does not
  describe. The codec is one module of `molt-codegen-abi`, used by the
  writer and the printer.
- *The origin of an offset, for each minor.* 3.13 and later: the offset
  counts characters from the row's start column over the lines of the
  row, each stripped on the right, with one for each newline, and with
  the indentation of the later lines counted. That is the segment before
  CPython dedents it, so the printer needs no dedent and a row of
  several lines needs no line number in the record. 3.12: a record
  exists only for a row on one line, and the offset counts characters
  from the row's start column on that line (`traceback.py` 3.12.16,
  lines 483-490).
- *The index.* The final program assigns the slots, as it does today,
  and writes one index in the application entry's object: one word for
  each slot. The word is the address of the records object, or one of
  two typed marks: `no build records`, or `not code`. Class statements
  share the slot space (`code_slots.rs:1-6`), and their slots get `not
  code`. The final program must know which code symbols have a records
  object. That is a typed mark on the operation that binds the symbol to
  its slot (`CodeSlotSet`). The program's bindings are checked against
  those operations today (`CodeSlotBindings::validate_functions`,
  `code_slots.rs:125`). Not traced: where the final program first sees
  the operations of a cached object job, which is where the mark must be
  read. The frozen lowering sets no mark, so its slots get `no build
  records`. A code symbol of the Rust
  lowering with no recorded row still has an object, of one byte.
- *The printer asks one question and gets one of three typed answers.*
  `Built(records)`: the code object holds a published slot, the index
  word is an address, and the file name and first line are the ones the
  slot's own code object has. `ProgramText`: the slot says `no build
  records`, or the code object is a clone that moved to another file or
  line. `replace()` can change only the file name, the name, the
  qualified name and the first line (`CodeReplacementMetadata`), and it
  keeps the slot and the table (`builders.rs:2430-2511`). CPython parses
  that text at run time, and so does Molt: with the old parser until
  slice 3, then with `admit_text`. `NoRecords`: the code object has no
  slot. I wrote that such a code object never appears in a frame. That
  was false: an extension can call `PyCode_NewEmpty`, `PyFrame_New` and
  `PyTraceBack_Here` (`cpython_abi_hooks.rs:8041-8065`). For `NoRecords`
  the printer prints no anchor and parses nothing.
- *Free threading.* The build writes the index and the records, and the
  program never does. A reader takes no lock and no reference. The
  answer is decided from fields of the code object that are immutable
  after publication.
- *The relocation, on all three backends.* The index holds addresses of
  data that other objects define. Every generated object already holds
  one such word, the generated-object ABI anchor: on Cranelift by
  `declare_data_in_data` and `write_data_addr`
  (`native_backend/mod.rs:209-232`), on LLVM by a global whose
  initializer is another global's address (`llvm_backend/mod.rs:328-347`),
  and WASM objects come from the same LLVM path, position independent,
  with wasm-ld resolving the address (`llvm_backend/mod.rs:197-203`). The
  application's resolver table is a second precedent with many such
  words (`app_resolver.rs:103-112`). So no backend needs a new
  relocation form. I read this; I linked nothing.
- *WASM.* The index and the records are data in linear memory and the
  same printer reads them. The two hosts call
  `molt_traceback_format_exc` and see only text, so no host code
  changes. An address in the index needs the data at a fixed place, so
  the records sit in an active segment, as the bytes of the position
  tables do today. They cost download bytes and memory at start in every
  program. Step B measures both on hello before and after. A passive
  segment, copied at the first print, is a choice for all the cold
  read-only data of the image together: the position tables are 9 times
  larger on the critic's count. It is not part of this slice. In a side
  module (`-shared`) the loader applies one relocation for each index
  word at instantiation; in a static link there is none.

*The two ways to deliver the records, and the one that stays.* I wrote a
second form in 95d5071328: the address and length ride on `CodeSlotSet`
as an operand and the runtime stores them in the slot. I withdraw it.

| For each code slot | Index placed by the linker (the design) | Operand on `CodeSlotSet` (withdrawn) |
| --- | --- | --- |
| Read-only image | One word: 8 bytes native, 4 on wasm32 | 0 |
| Code in the image | 0 | The address and the length made at each of the constructor sites: about 2 instructions |
| Heap | 0 | 16 bytes in the slot table (`CompiledCodeSlot`) |
| Instructions at startup | 0 in the program. In a position-independent native executable the loader relocates one word for each slot. In a static WASM link, none | About 4 for each code object the program publishes: 2 for the operands and 2 stores, in a call that already runs |
| Dead code | The records object and the index word leave with the slot | The same |
| Runtime ABI | No entry changes | `molt_code_slot_set` and the operation's lowering in each backend |

The index wins for three reasons. Startup instructions on hello are a
counted number, and the operand form adds some for every code object in
every run. The records are constants of the whole program, and the
contract says such facts are fixed-offset loads with no run-time
binding. The operand form widens a runtime entry and one operation in
each backend, and the index widens none. Neither form is measured. One
cost of the index is not in the table's favour: the loader's
relocations cover every slot of the program, and the operand form pays
only for modules that run. Step B counts startup instructions on hello
before and after, with the loader's work included. If the relocations
show there, the finding goes to the integrator with the number; the
slice adds no second form on its own.

*What slice 1 does not do.* It does not shrink hello. `compile` holds
the old parser in every program until slice 3. Slice 1 removes the parse
at traceback time for code the build made, and it removes one of the two
readers that keep the parser. The cost at build is one small parse for
each distinct row that passes the text test, about 27% of the rows on
the critic's count.

Modules that the frozen Python publishes keep the run-time parse until
the hard switch. Their share of the code objects of a real program is
not measured.

One named difference from CPython: CPython reads the file again at
traceback time and parses what it finds. Molt's record belongs to the
text that was compiled, as its positions already do.

The slice lands in two steps: first the deletion of the seven dead
intrinsics and the entry shapes, then the function, writer, carrier and
printer together. The second step cannot be split, because a table
without its printer or a printer without its table changes carets.

Slice 1 can start now. The generator and the tables of slice 3 can start
now for all four minors. The tokenizer port and the helper records wait
for the parser C text. HF-1416 stays open until slice 5 lands and no site
is untyped.

**Not checked.** The probe used a toy tokenizer: no indentation, no
f-strings, no continuation lines. So no indentation rule and no f-string
rule fired on any minor. It emitted no `Tree`. Its interpreter ran 8 of
the 9 position forms; no case reached the ninth (from a node to the end).
The 83 programs are mine, not CPython's tests. `_metadata` was not read:
the 3.15 parser C is not here. No linked program was measured; the 96 KB is a
single-file probe. A program sets its version at start in the
application entry (`molt_sys_set_version_info`,
`owner_scans/application_entries.rs`). `molt-cpython-abi` is an unconditional dependency of `molt-runtime`
(`Cargo.toml`); what a program without extensions links from it is not
measured. The critic's three verdict gaps (parentheses, indents, digits)
were read in Ruff's source, not run. CPython's parse time alone is not
measured: both CPython numbers include work after the parse.

### Whole-module lowering and code generation

Read the Python-side steps here as history. Under
[the switch](#the-switch-adopted-2026-12-23) no Python consumer is rewired
and no mixed program is extended. The source, provider and publication
contracts still hold.

Use the settled `ProgramSource` as the owner of source coordinates, lexical storage,
scope graphs and declaration identities. Lower a module as a unit with its published
declarations, ordered initializer, module and class frames, and reachable activation
bodies. The declaration query fixes symbols, signature and cell layout before the
initializer and bodies consume them. Import and namespace analysis supplies the proved
facts for each read. `ImportedFunctionPublication` records possible normal-exit value
origins and its outstanding obligations. While an obligation remains, the read retains
the runtime namespace and initialization protocol. This includes imports of partially
initialized modules and failed providers that may be retried.

Module initializers and callable bodies use one assignment traversal. Evaluate
the right side once and visit targets left to right. Each unpack finishes
before its child stores start. A later failure leaves earlier stores visible.
Only the name destination depends on lexical storage. At module scope a
deletion consumes the live globals mapping, including its static cells,
and raises on an absent binding. Attribute and subscript targets evaluate
their addresses at the point of mutation. The chained module stores witness
in `source_bodies/module_initializer.rs` exercises these effects together.

Once the module frame is entered, an explicit raise and the failure arm
of an assertion use the same exception origin and unwind as a callable.
The initializer owns cache removal on failed imports and leaves the frame
once. In the HF-1033 probe the outer module-name check in `test.support`
obscured the refused raise. The initializer now publishes the first inner
refusal recorded by the shared emitter, as callable lowering does.

A live execution frame owns loops and protected regions. A lexical scope
owns the place where an exception target is stored. These are independent
facts. A module has a frame and the binding lives in the module dictionary.
Bind through ordinary assignment, then publish None and delete from that
same module on every handler exit, including a break through the handler.
An initializer still cannot return from a function. The module handler
witness checks both the destination of cleanup and absence of a local home.

Linux 86a0a1a8 at f0578f5d3d lowered 187/195 modules in the staged source
control, up from 164 with no losses. It produced 1,209,674 ops across 6,218
functions in 11.457 s cold. This remains a partial front-end result.
A place is evaluated once before reading its old value and evaluating the
right operand. A module writes the result through the same lexical
destination as assignment. Deletion checks a suspended local in its
activation before publishing the missing value there. The next resume
and a frame proxy observe the same slot. Attribute and subscript deletion
use the captured receiver and key regardless of suspension.

PEP 709 puts a comprehension target in the enclosing code object's
`co_varnames` even at module scope. A captured target also contributes
a cell. Use the symbol table's block kind for every code owner, including
the root, and publish the variable and cell order from its code layout.
Namespace frames give each target a private temporary or cell. The mapping
still holds its previous binding on normal and exceptional exit. For
`x = 8; items = [x for x in data]; seen = x`, CPython 3.15.2 lists x in
both co_names and co_varnames. The initializer must issue one module
store of x, no module write by the loop and a live module read after it.

Deferred namespace annotations use one plan from the code layout, for a
module and a class alike. The plan has one entry for each emitted copy of
an annotation: its expression, its name and its ordinal. Two annotations
of one name get separate ordinals. A module records every annotation and
publishes its evaluator before the body. A class records only those inside
a compound statement and publishes its evaluator after the body. Its set of
executed ordinals lives in a cell that the body creates and the evaluator
captures. The body adds an ordinal after the assignment of the statement.
The evaluator reads the live set before each expression, in entry order.
An annotation that the plan does not hold is refused (`AnnotationSlot`).

CPython emits a `finally` suite again for each exit through it. The order is
the copy of each `break` or `continue` at that statement, then the normal
copy, then the exception copy (Python/codegen.c lines 539–677 and 2364–2470).
Each copy appends its own entry (Python/compile.c lines 1190–1234). In
`except*` the `else` suite follows the handlers. No other statement copies a
suite. The layout names a copy by the copy that holds the `try` statement,
that statement, and the exit. Lowering finds its copy by the same key, so
its own order (the exception copy first) and the dead code that it skips do
not matter. A callable in such a suite has one lowered body. Each copy makes
its own function object, defaults, closure and decorator calls. A class body
is code of the enclosing frame, so each copy holds it.

Earlier targets use eager evaluation and
future annotations keep their string protocol. In both modes even a
non-simple target requires an initial mapping. CPython 3.12.16 evaluates
the non-simple annotation last for effects only (Python/compile.c lines
6319–6335 and 6421–6426), while 3.15.2 defers only simple targets.

The CPython 3.15.2 oracle for a skipped first statement followed by an
executed annotation reports `{1}` in `__conditional_annotations__`.
See Python/codegen.c lines 804–967 and 5712–5744 and Python/compile.c
lines 1298–1325 (PSF-2.0). Keying by name would conflate statements and
collecting expressions at runtime would lose the initial evaluator.

Precompiled standard-library code follows the same rule. Code and checked import
summaries can be shared by content. A mutable Python object created by an initializer
belongs to that interpreter's initialized namespace. The pinned upstream
`urllib.parse` witness appends a scheme to `uses_netloc` and checks `urlunsplit`
before the append, during the change, and after restoration. This exercises a
different dependency from the byte identity of the precompiled function.

Use the resident compiler request that already holds the admitted source revision.
Publish sealed function records into `molt_ir::addressed_program::AddressedProgram`,
with existing code slot and module registry bindings. For an admitted module this
replaces `store_body_record` and its source callable companion, Python
`SourceBodyPublication.read`, the Python module visitor and assembly sidecar, and the
body encoding through `FunctionWireSeed` and `BackendIrProgram.write`. Keep the typed
function value for its first verifier and codegen consumers. Persist a body only where
the existing addressed store needs it. Python orchestration can carry the ordered
identity of those results while it still launches builds. A mixed program attaches
its other bodies through the existing addressed function contract. The destination
owns program order, code slots and the registry. It admits compiler-owned bodies
by digest in one batch, then moves the typed operations into that order. Module
initializers and declarations publish the existing code-location table and frame
binding. The compiled declaration schema generates the Rust producer and the runtime
reader so they share layout and execution tags.

Before an initializer adopts the new owner, carry the same import-site decisions
that currently select fixed registry slots, the default transaction and a live
`__import__` lookup. Retain the runtime protocol for relative imports and sites
with unresolved effects. Fixed imported children still initialize before the
parent is bound, and package `from` imports prepare the whole fromlist before
reading any members. Preserve the existing refusal diagnostics for unsupported
source, with the same locations and applicable binding evidence.

Issue the frame-writer premise from the full emission closure, including
selected dormant bodies and admitted native providers. Pass the same
premise to each body owner and to artifact reuse. A writer edit or
withdrawal must invalidate the bodies whose specialized bindings depended
on the previous answer. The generated-code witness must preserve the
writable result, recover the stable specialization and reproduce the
writable result after restoration.

Frontend preparation computes `global_layouts` from declaration and namespace
facts. The successor's ordinary build uses that layout, the source closure and
the admitted native specs to construct the registry once before lowering.
The registry derives package fromlist path probes from source namespace facts and
active native exports. Native-provider body ownership passes its existing publication
checks during assembly. Carry those results into the Rust owner through the
declaration and source-effect queries. Fixed import bodies retain site decisions about their
consumed registry rows. Unrelated registry edits preserve the body digest.
A fixed row's symbolic identity belongs in the function body. Its dense ID
belongs in final program assembly.

Run local verification and reusable codegen planning from sealed body and declaration
dependencies when they are available. The current `_run_tir_materialization` collects
every frontend result before `_prepare_backend_ir`, preventing this work from starting
on an already complete module. Link target selection, dense slot assignment and
rewrites that actually depend on the final program keep their respective program
dependencies. A module's runtime initializer and every operation that can call into
Python retain source order. Compiler work order can vary while publication order,
code identities and artifacts are derived deterministically from their inputs.

Record the source closures and exact lowering work removed on the five-import
compile and edit, a class-heavy SQLGlot workload, and a withheld workload with
different execution features. Compare ordinary native LLVM and linked Pure Wasm to
the pinned CPython results. Exercise changes to a declaration read, a same-shaped
binding and an import cycle, compare each edited artifact with a clean build, and
repeat independent builds under different compiler scheduling or hash seeds.
Measure the cold and edit CLI wall time, retained body rows and bytes, and Python
initializers, chunks, bodies and operation materializations. Track per-module
refusals and verify the existing ledger obligations targeted by removed code.

| Ledger work | Evidence required from the module owner |
|---|---|
| HF-981, HF-822, HF-65 | An ordinary build completes through the Rust owner without Python parsing or binding for each admitted module. Exercise target syntax and scope rules against each supported pinned CPython, independently of the host interpreter. |
| HF-254, HF-266, HF-516, HF-793 | A compiler change that leaves the selected producer invariant keeps its records. The record retains typed declaration facts and never decodes admitted operation rows through Python. A normal edit carries no Rust-owned bodies back through the client, and a deliberately unencodable fact produces a source-located diagnostic. Maintain incremental and fresh artifact equality. |
| HF-203, HF-803, HF-804, HF-805 | Differential traces cover rebinding before and during class construction, replacement of builtins, qualified decorators, live class mapping calls, and bound parameters whose default values came from a runtime lookup. Inspect the generated reloads and builtin lookup path for the last row. |
| HF-847, HF-964, HF-202 | A typed declaration used across a module boundary agrees between cached and fresh lowering. Exercise changed type and binding origins with identical signature shape. Count the Python-shaped operand and class summary producers removed. |
| HF-871, HF-905, V1-15 | Check definition code-object reuse separately from frame-object identity. Exercise repeated closures, traceback observers and changed source behind the same loader name. Run the independent activation and loader criteria in their owning ledger rows. |
| HF-732, HF-940 | Project typed elaboration and specialization refusals into ordinary CLI diagnostics, retaining the site and missing fact a user can act on. Preserve the broader optimization remarks criteria in the ledger. |
| HF-250, HF-865, HF-938, HF-908, HF-458 | Retain the separate no-op, source-store retention, discovery and backend-edit acceptance. Measure frontend and backend together before qualifying incremental wall time and use the resulting compiler profile to decide the PGO and allocator experiments. |

## Building for the far road

HF-285, HF-926 and HF-938 require two different checks on incremental discovery. Within one
revision, propagate new member and activation facts to a fixed point. Across edits, removing a
writer or import can retract facts, including facts that a cycle appears to support by itself.
Compare each edited solve with a fresh solve after inserting, removing and restoring a member.
Include a cycle with one external support and another with two. An unchanged published answer
can stop propagation to its readers. Measure the affected computation and retained state before
choosing finer-grained maintenance over recomputing an affected component.
[Szabó et al., OOPSLA 2018](https://real.mtak.hu/113768/1/3276509.pdf) ·
[Szabó et al., PLDI 2021](https://www.pl.informatik.uni-mainz.de/files/2021/04/inca-whole-program.pdf) ·
[Salsa revision algorithm](https://github.com/salsa-rs/salsa/blob/master/book/src/reference/algorithm.md)

A provider's normal exit describes its completed namespace. A circular import can bind a
different object earlier through a module getter. Check the intermediate binding and the final
binding in one executable trace before consuming an exit fact at a cross-module call. Include
failed initialization and retry in import-order qualification.
[CPython import initialization](https://github.com/python/cpython/blob/v3.12.0/Lib/importlib/_bootstrap.py)

The Rust compiler is written for uses that do not exist yet. Each constraint below costs little now
and is expensive to retrofit:

1. **A query database, not a pipeline.** Every phase is a demand-driven, memoized query over typed,
   content-addressed inputs (the Salsa model ty uses). The same engine then serves batch builds,
   edits, a language server, notebooks, build-system plugins and a development JIT, without a second
   implementation of any phase.
2. **Deterministic and hermetic.** Output depends only on recorded inputs; iteration orders are
   fixed by content, never by hash seed or thread timing. That makes caches shareable across
   machines, builds reproducible and provenance verifiable.
3. **Library first.** The CLI is one client of compiler crates with stable typed interfaces; no
   phase reads process-global state or the environment except through the typed request.
4. **Send and Sync throughout.** No global mutable state and no reliance on a single thread, so the
   compiler runs phases in parallel, serves many requests in one daemon and stays correct in a
   free-threaded world (HF-980).
5. **Typed identity and arenas.** Interned typed ids for modules, bindings, functions and sites;
   arenas instead of reference-counted graphs; no string-keyed maps of Python-shaped data.
6. **Explanations as data.** Every refused optimization and every guard records a typed reason with
   a stable id (the rule that a lost fact says why). Users, the language server and AI coding agents
   read the same reasons to change a program so it compiles to faster code.
7. **Target-parametric value representation.** Boxing and pointer tagging are a target fact, not a
   constant: arm64e pointer authentication, memory tagging (MTE), CHERI capabilities and the
   WebAssembly GC proposal each constrain which bits a tagged value may use.
8. **Versioned grammar and semantics.** Python minors arrive yearly (3.16 and later); the parser pin,
   the verified subset and target facts move by data, with differential proof per minor.
9. **IR that tools and models can operate on.** Stable, versioned, serializable IR with checked
   rewrites (HF-204), so learned heuristics and AI agents can propose optimizations that the
   compiler verifies instead of trusts.

### Query dependencies and persisted answers

HF-938 and HF-285 can exploit equality at two boundaries. Within the compiler, a reader
can depend on a projection such as import candidates or source demands. In storage, different
query keys can address the same verified answer. Neither requires weakening the premise of a
query. A change in a dependency must still reach the producer so it can validate or recompute
its result. A learned predictor may select an encoding or suggest work to prefetch. Semantic
reuse requires current evidence for every dependency the query read, including negative answers.

On the 2026-12-01 discovery recordings, group by source path and digest, producer, parser,
module and package context, selected body and arguments, scan mode, target, platform and
purpose. Compare consecutive distinct premises within each group in recording order. Compare
canonical structured output, including source coordinates and list order.

| Workload | Changes of premise | Equal complete answers | Equal imports | Equal source sites | Equal source demands |
|---|---:|---:|---:|---:|---:|
| Five-import | 18 | 14 | 18 | 18 | 14 |
| SQLGlot | 4,777 | 4,620 | 4,772 | 4,770 | 4,631 |

Foreign writes and opaque activation sources changed together on 2,944 SQLGlot transitions.
These counts measure potential downstream cutoff after validation. They do not establish
that either input can be removed. An edit trial should count executions of readers of each
projection and compare the final product with a fresh solve, including deletions.

The corresponding SQLGlot product cache had 51,148 import-scan keys referencing 10,367
physical extents and 6,053 distinct payloads. Reading the extents and verifying their
SHA-256 digests accounted for 94,131,395 payload bytes, of which 55,813,142 were unique.
Five-import already shared all 769 distinct payloads across 2,358 keys. Reusing an extent
across packs needs a live base for the lifetime of every reference. Charge pinning, index
bytes, lookup and collection time before treating the 38,318,253-byte difference as savings.

In a separate bounded cache sample, training a 16 KiB Zstandard dictionary with every SQLGlot
module excluded reduced indexed storage on 28 held-out SQLGlot extents from 35,108 to
30,890 bytes, including the dictionary. Resident median verification and JSON parse took
20.44 µs raw, 26.19 µs with the prepared dictionary and 28.90 µs with standalone Zstandard.
A learned reference selector on 149 disjoint-source recorded scans saved 1,266 bytes versus
a shared dictionary while introducing four cold base reads totaling 6,088 compressed bytes.
Compare absolute bytes and first-read latency on the product storage tier before introducing
a format dependency. Preserve direct lookup by typed key and verify the reconstructed payload.

The SQLGlot 30.24.0 lowering corpus has a different access pattern from the
small discovery records. On macOS arm64, the current writer replayed 181 real
lowering records (162,860,457 bytes) into two fresh stores on the build volume.
SQLite publication took 18.93 and 13.40 seconds, including 18.63 and 13.07
seconds in COMMIT. Starting all transactions took less than 2 milliseconds in
each run. Replaying the same bytes through the existing immutable frontend
pack writer took 7.64 and 6.62 seconds. A fresh reader verified every payload.
Encoding each module as an independent Zstandard level-1 frame used 19,802,632
bytes, 0.128 seconds of encoding and 0.069 seconds to decode and compare every
result. These are storage and codec measurements under concurrent host load.

The resident compiler can request individual functions. For the same 7,139
function bodies, the grouping of independently decompressible Zstandard
level-1 frames changes the cost of reading one function. The following figures
exclude metadata and indices. Each function contributes one sample to the
read-size distribution. A body larger than the grouping target gets its own
frame.

| Frame grouping within each module | Frames | Compressed body bytes | Mean bytes expanded for one function | 95th percentile |
|---|---:|---:|---:|---:|
| One function | 7,139 | 19,821,808 | 20,948 | 86,709 |
| Up to 64 KiB | 1,891 | 16,919,287 | 62,243 | 86,709 |
| Up to 256 KiB | 655 | 15,845,045 | 222,229 | 261,482 |
| Whole module | 181 | 15,179,131 | 4,890,242 | 18,243,433 |

Preserve each function's existing digest as its identity across storage and
transport. Use observed cold and edit requests to evaluate physical grouping,
including index reads, cache memory, evictions and end-to-end compiler time.
The measurements above assume an equally likely read of every function. The
current lowering reader still admits whole modules.

A three-revision import fixture illustrates why the reader's actual requests
matter. On each of native and linked Wasm, provider withdrawal changed five of
94 final functions. The next edit changed two of 96. With all earlier body
digests resident, the native requests needed 10,963 and 7,601 uncompressed
bytes. The corresponding Wasm requests needed 10,955 and 7,593. In both edits
every new function in an affected module changed together with the rest of
that module. Whole-module and per-function grouping therefore expanded the
same number of bytes on these edits. This grouping replay used the final IR
from executable differential tests. It excludes eviction and index traffic.

Across targets, 86 bodies totaling 1,065,575 bytes matched exactly in each
revision. The native and Wasm fixtures had different source roots. Aligning
only application source paths and their matching literal values for diagnosis
left two differing functions, both in the `sys` initializer. Shared storage
can reuse bodies whose actual digests agree while each program retains its
own target, source paths and code-generation identity.

### Checking the discovery result

Use a positive rule stratum for current reachability. A candidate set closed under the rules
covers every derivable fact. To claim exact closure, every retained fact also needs support
from current inputs. A derivation rank can check this independently of solver order: each
proof cites a rule and lower-ranked premises. The rank belongs to the derivation, so cyclic
source graphs can still have finite proofs. An unknown runtime writer or unresolved request
remains an explicit obligation outside such an exact claim. Check negative conclusions only
after their supporting stratum settles.
[Szabó et al., OOPSLA](https://real.mtak.hu/113768/1/3276509.pdf)

For a call-time binding, check the emitted event ID, source generation and transfer across
each incoming normal or exceptional edge. Lean can prove coverage by induction over paths
once those transfer rules have concrete semantics. The existing TIR translation validator and
Python expression model cover narrower domains. An import removed from the graph requires a
forward coverage argument for every realized request. Use the existing independent-checker
policy and TIR proof-kind registry when a TIR pass consumes such a fact.
[Typed identity and independent checks](foundation/typed_identity_state_machines.md)

The default Lean build proves ranked closure for positive rules and specializes it to a
directed graph of roots and admitted candidates. The Rust fixture checker independently
resolves names in initializer, owner and contextual-call scans against the supplied catalog
and checks reachability with petgraph. It detects both an omitted reachable module and a
retained cycle whose last external root disappeared. Both checks take the emitted candidate
edges as input. Proving that every realized import produces an edge or runtime obligation
remains HF-938 work.
[Lean reachability theorem](../../formal/lean/MoltTIR/AbstractInterp/DiscoveryCertificate.lean) ·
[Rust discovery checks](../../runtime/molt-discovery/src/closed_world/tests.rs)

The product regression removes one, then both, external calls into mutually recursive
functions and restores one call. It compares fresh and reused discovery, including
deferred body demands, and observes persisted scan and Rust syntax-store hits. Quint models
publication under concurrency. Its named runs finish old work after a source or dependency
edit, finish unaffected work after a sibling edit, and publish identical work from two
builders. The proof gate checks which schedules actually ran. Production correspondence for
these overlapping schedules and the cost of a Rust incremental solver remain open.
[Discovery regression](../../tests/cli/test_cli_import_collection.py) ·
[Quint cache model](../../formal/quint/molt_cache_coherence.qnt)

### Discovery and entry resolution contract

A build can declare a caller that source analysis cannot see. For each
`SupportRole::Explicit` module ID, namespace settlement joins a possible
observation of that module's globals into the same premise as a source
reflection. A caller can request fresh execution and inspect the result
without an attribute read in the module. A package parent or dependency
does not inherit this property merely by being in the closure. HF-956
measures the consequence of omitting the fact. The other source of the same fact is
a reached private execution capability. The qualified callable catalog
classifies namespace effects for both exact and computed member reads.
Discovery uses its existing reflection rows. A runtime-selected body
requires an unbounded target set until the program proves a smaller one.
The registry still admits exactly the same modules.

This contract governs entry resolution and module discovery in Rust. Slices 1a
and 1b built them. The pinned CPython of the target minor is the oracle. The
Python discovery is donor text, never an oracle.

**Inputs.** The entry selector (a script path or a `-m` module name), the
invocation directory and `safe_path`. The target: platform, architecture and
Python minor. The ordered program roots and their aliases, and the admitted
external roots and packages. The pinned stdlib root and profile, the include
modules and the runtime import machinery.

**Outputs.**

- The entry: its module name, file, package flag and `sys.path[0]`.
- For each module of the program, one provider: a source file with its package
  flag, ordered namespace portions, an admitted native artifact, a fixed
  provider, or absent. Each module carries its reasons (entry root, entry
  closure, runtime import root and closure, core requirement).
- The import edges, each with its source key.
- The facts the build record binds: file digests, directory listings and
  negative lookups, as typed facts. Rust emits them; no audit hook observes
  them.

**Invariants.**

1. Resolution: each provider is the one CPython's `PathFinder` selects for the
   same name over the same ordered roots, after the stated exceptions.
2. Closure soundness: every module that CPython imports when it runs a corpus
   program is in the program's module set. A superset is allowed (E5).
3. Determinism: the same inputs give the same set, the same edges and the same
   order.
4. Identity: modules and providers cross the boundary as typed identities.
   Facts are keyed by content identity, never by an absolute path. A reclone
   or a moved checkout keeps every fact whose content did not change.
5. No Python runs these stages on the product route.

**Oracle.** The target's pinned CPython runs with `-I -S -B` and `sys.path`
built from the same roots. The test runs the same flags. `-S` follows E3: with
`site` loaded, 3.15 imports eight startup modules (`os`, `stat`, `abc`,
`posixpath`, ...) from frozen code, and they would answer "builtin". It answers each name with
`importlib.machinery.PathFinder.find_spec` (and the builtin and frozen
importers). The differential compares, module by module, the provider kind,
the file relative to its root, the package flag and the ordered namespace
portions. The subject uses the build's release declaration for both provider
queries and closure checks. Only indexed members can resolve from the pinned
root. The comparison tags a reached file from either stdlib root by its
relative path and continues to check the package flag. Omitting the release
declaration made all 71 upstream members appear absent on 3.15.
The universe is every module in the pinned `Lib` and every module
under the corpus packages. Closure soundness compares CPython's imports while
running each corpus entry with the program's module set.
[Resolution differential](../../tests/test_import_resolution_differential.py)

**Stated exceptions.** This list is closed. A difference outside it is a
defect in the subject, never a tolerance. Each line names the diagnostic the
user sees.

| Id | Molt differs from CPython | Diagnostic |
|---|---|---|
| E1 | An import whose name does not reduce to finite strings at build time is refused ([0216](../spec/areas/compat/contracts/dynamic_execution_policy_contract.md)). CPython resolves it when it runs. | Build error at the call site, for example `dynamic import argument expansion` or `non-literal __import__ level`, with the file, line and column. |
| E2 | Writes to `sys.path`, `sys.meta_path` or `sys.path_hooks` at run time do not change resolution. The search plan is fixed at build time. | New in 1a: build error `module search path is fixed at build time: <file>:<line> writes sys.<name>`. |
| E3 | Zip archives on the path, `.pth` path entries and code, and `sitecustomize`/`usercustomize` take no part in resolution. | New in 1a: build error `module <name> resolves only through <entry>, which Molt does not read; add the directory as a module root`. |
| E4 | The stdlib resolves to the pinned, patched stdlib and the fixed-provider table: Rust intrinsics stand in for CPython's C modules. The differential compares through that stated map. | None for a mapped module. An unmapped C module gives the existing missing-provider error with the module name. |
| E5 | The module set can hold modules CPython does not import on a given run: imports in untaken branches and `ImportError` fallbacks. | None. A module CPython imports that the set lacks is a defect. |
| E6 | Native extensions load only from admitted, source-built packages. CPython loads any `.so` on the path. | Existing build error: `module <importer> imports <name> (<path>), which resolves under an external root outside every admitted external package; admit its package ... or move it under a program root`. |
| E7 | Resolution follows the declared target platform and Python minor, not the host. | New in 1a: build error `module <name> is not available for target <platform>/<minor>`, when only another target provides it. |

For closure, start at the script, following successful import edges.
Record fast-path imports of modules CPython already loaded and requests
through importlib. Isolated startup, the runpy harness and the observation
code have their own roots. A module they import also counts if the program
requests it. The [resolution differential](../../tests/test_import_resolution_differential.py)
owns the exact E4 edge map in `_PROVIDER_EDGES`. It ends a CPython
implementation dependency only at its patched importer. Both CPython
endpoints must come from its stdlib and the importing provider must come
from Molt's stdlib. A direct program import, another importer and a local
module shadowing the provider still require resolution.

On the SQLGlot route the patched providers use the following facilities.

- Regular expressions, JSON and formatting use the Rust engine, codec
  and string operations. Date, decimal and heap operations use intrinsics
  in the public modules.
- Annotation evaluation, signatures, data class fields and typing use
  compiler metadata and runtime primitives. The traceback and warning
  providers own their formatting. CPython's generated list of disabled
  extensions describes that CPython build.
- The metadata provider uses the runtime package index. The path provider
  uses the shared path, stream and file metadata owners. Threads and
  weak containers use the runtime registry and weak container operations.

For `sysconfig` only the oracle's own generated POSIX build variables
may be absent. [Molt derives configuration from the running binary](sysconfig_build_values.md).
Program roots and other sources still require ordinary resolution.

Three more stated classes count in the differential's summary, not as
failures. "Unavailable (HF-855)": a module, or a data directory inside a
package, that the selected target’s generated `STDLIB_INDEX` row records as missing; the test reads that list as its one authority. "CPython
test-only, excluded": CPython's own test helpers, named in the test's
`_STATED_ABSENT`. "Package data, not carried": a data directory with no module,
inside a package Molt ships, which CPython answers as a namespace package
(HF-820 names them).

The map holds no stub. The generated `posixpath` stub, which raises on every
attribute, does not stand in for `genericpath`. The no-op `dis` subset does not
stand in for `opcode` or `_opcode_metadata`. Those three are defects in the
patched stdlib, not exceptions.

## Phase 1 progress

- HF-1164 (2026-12-16). The scope walk records which global slots an
  explicit lazy declaration can populate. A semantic lookup through globals
  can run an initializer after reading the binding and before the next
  operation. The existing import effect invalidates callback-writable facts
  there. A local variable and a capture for a dormant body do not resolve a
  module slot. This is conservative when a declaration was overwritten.
  Admission still awaits runtime resolution, raw namespace aliases and retry.

- HF-1166 (2026-12-16). Protocol 51 removes the caller-selected upstream
  module list. The CLI supplies a release root and the Rust filesystem host
  binds the target inventory once before discovery. Each reached member has
  one generated record for path, digest and runtime edges. The CLI derives
  emitted paths relative to that root, preserving package initializers.
  This leaves custody unchanged for 282 release-specific source records.

- R1, source admission (2026-11-29): `runtime/molt-discovery` parses a module for a target minor
  with the Ruff parser crates pinned at release 0.17.6 (`a7ba68b491`) and applies the CPython
  parse-time rules Ruff does not enforce (`src/admission.rs`: `try`/`else` without `except`, type
  parameter defaults before 3.13, unknown `__future__` features from 3.14, `lazy from __future__`
  on 3.15, `\N{...}` names gated by each minor's Unicode database). One maintained repair adds the
  algorithmic Tangut ideograph names CPython 3.13+ resolves
  (`vendor/rust/ruff_unicode_names2/molt-repair.diff`). The differential
  `tests/test_molt_discovery_parse_acceptance.py` compares admission with each minor's own `ast`
  over its standard library and Ruff's parser corpus: 1,251 / 1,198 / 1,220 / 1,259 sources for
  3.12 / 3.13 / 3.14 / 3.15, zero mismatches. R1 replaces no Python yet: discovery still parses with
  CPython's `ast` until [the switch](#the-switch-adopted-2026-12-23) deletes it.
- Rust text literals use Ruff's admitted token ranges and Molt's shared Unicode escape decoder.
  The syntax tree and scalar facts carry `PythonString`, preserving each Python code point across
  ordinary strings, implicit concatenation, f-strings and t-strings. Ordinary values use Ruff's
  cooked text. When the source span needs decoding, literals share the `unicode_escape` codec's
  escape step. The source path handles raw flags, escaped braces
  and physical newlines. CPython 3.12 decodes escapes in raw f-string format specifiers. Later
  targets use the tokenizer's raw flag. Spelling-only projections require scalar UTF-8 and retain
  runtime obligations when an exact name cannot cross that boundary. Literal ops and declaration
  docstrings use the existing surrogatepass byte representation. [Ruff's representation](https://github.com/astral-sh/ruff/issues/13666)
  · [RustPython's use of Ruff's ranges](https://github.com/RustPython/RustPython/pull/5629)
  · [CPython 3.12](https://github.com/python/cpython/blob/v3.12.16/Parser/action_helpers.c#L1193-L1208)
  · [CPython 3.13](https://github.com/python/cpython/blob/v3.13.18/Parser/action_helpers.c#L1292-L1315)
- R2a, the crate's first product consumer (HF-938, 2026-11-29): `molt-discovery` lowers Ruff's AST
  into a CPython-shaped arena tree (`src/tree.rs`, `src/lower.rs`) and ports `Python/symtable.c`
  per target minor (`src/symtable.rs`). Discovery, frontend analysis, import-graph replay and
  release stdlib staging read each module's namespace declarations (universe, initializer
  bindings, isolate spawn line, flat callables) from the build's own `molt-backend` over the
  backend protocol (protocol 8, `syntax_facts`; `backend_compile_daemon.md`), one request per
  discovery wave, with a content-addressed record per producer, target minor and text. The Python
  producers (`python_source_module_names`, `python_namespace_name_universe`) are deleted. The
  differential `tests/test_molt_discovery_syntax.py` compares the tree and the names with each
  minor's own `ast` and `symtable` over its standard library and Ruff's corpus: zero mismatches
  for 3.12-3.15. Scan vectors before and after are equal (five-import 783, SQLGlot 10,673). The
  Rust producer computes SQLGlot's 181 modules in 40 ms (47 ms round trip) cold and 2 ms (9 ms)
  from the store, against 1.8 s and 0.61 s in Python. CPython's `Lib/symtable.py` treats any table
  named `top` as module scope; the Rust port reads real scopes, so a `def top`'s locals no longer
  enter the universe.
- The per-wave `syntax_facts` requests (0.18 ms each warm, 26 waves on five-import) end at the switch,
  which deletes that exchange; batching waves
  earlier was measured and refused (it described 308 sources instead of 42 and raised warm CPU).
- Q1, the raw namespace summary (HF-938 R3, 2026-11-29): `molt-discovery` computes each source's
  namespace-write summary (`src/namespace_summary.rs`) over the canonical tree
  (`src/canonical.rs`: CPython private-name mangling and the function-body annotated-assignment
  rewrite), with the lexical regions and declarations it reads (`src/lexical.rs`) and native support
  slices (`src/support_slice.rs`). The record is keyed by producer, minor, text, package and support
  selection, and travels in protocol 9 (`ModuleSyntaxFacts.namespace`). Scans seed their AST
  admission from it, frontend lowering reads the module's own writes from the source catalog
  (`PythonOwnNamespaceWrites`), and the intrinsic record and release stdlib archive no longer store
  summaries. The Python producer (`_NamespaceWriteCollector`, `_MappingFlow`, `_star_local_names`,
  `python_namespace_summary` and their helpers, about 2,090 lines) is deleted. The list and dict
  native-method write table and the import-spec attributes moved into the identity catalog, which
  projects them to Python and Rust. Before deletion the Rust summary matched the Python one on
  3,212 of 3,212 comparable sources (host stdlib at minors 12 and 14, Ruff's corpus, SQLGlot, and
  1,064 native support slices). Those recorded vectors were deleted on 2026-12-13 with the other
  Python-mirror tests. Measurements: see
  the HF-938 row.
- Plan of 2026-11-30 (HF-938), replaced by step 3 of [the order](#execution-and-acceptance): the binding solve becomes Molt's single
  closed-world analysis, not a port of the Python fixpoint. Part 1 is per-module tables built from
  one source (scopes, graphs in evaluation order, SSA); part 2 is one least-fixpoint solve over the
  program's tables (Andersen-style points-to, an on-the-fly call graph, and the premise, demands and
  module graph as derived relations), whose typed facts TIR reads directly. Its crate-only parts
  land first: C1 tables, C2 unit transfer (with the recorded-premise adapter), C3 rules and final
  state, C4 the second stratum and the facts schema; then the switch deletes the Python producers;
  then TIR consumers T1-T4. CPython 3.15.2 is the only oracle. The recorded scan vectors
  (five-import 783, SQLGlot 10,673) are history.
- C1, tables (HF-938 core, 2026-11-30): `src/closed_world/` builds the scope tree and each name's
  storage, each scope's control-flow graph (effect points, exceptional edges preserving effects
  that may occur before a raise, `finally` bodies built once, inline PEP 709 comprehensions) and its SSA form (Braun et al.,
  with memory variables clobbered at effect points). Crate-only; no product consumer. Every SSA form
  agrees with an independent iterative reaching-definitions analysis over the basic differential
  programs. Cost on SQLGlot's 184 files (84,549 lines), release, one thread: 66 ms to parse, lower and
  canonicalize; 110 ms for tables (1.30 us per line).
- C2, the unit transfer for module and class bodies (HF-938 core, 2026-11-30):
  `src/closed_world/transfer/` evaluates a unit's SSA values and expressions to identities and
  hash-consed static results under a premise. Effect points run code only where the transfer proves
  it (canonical imports and known wrapper decorations do not); activity and values are solved
  together to their least fixpoint, and loops by rounds. It covers name resolution with the builtins
  fallback and dirty-slot widening, star imports, imports and member values, displays, arithmetic,
  comparisons, subscripts, iteration and unpacking, target-property and intrinsic-acquisition calls,
  the builtin call and method shapes (`facts/builtin_shapes.rs`, ported from
  `python_builtin_shapes.py`), keyed `globals()` methods, and class bodies started from the bindings
  captured at their definition. The recorded-premise adapter (`premise.rs`) gives Python's
  callback-writable set on all 375 recorded analyses (five-import and SQLGlot). Compared at that time,
  as history, with the five-import program's 163 module-body binding analyses recorded from the Python producer;
  35,245 of 35,377 module- and class-body expression identities agreed. On 2026-12-13 the
  recorded-vector agreement tests and their fixtures were deleted: they only mirrored the
  Python pipeline, and their recorder was gone. The Rust transfer also projects function,
  lambda, and generator-expression units. The five-import and SQLGlot replays agree on import
  lists, source bindings, and source sites for all 11,442 replayed module and owner scans. Other
  projections still differ, including callable and element provenance, call imports, and demands.
  At that milestone, product discovery used the Python binding solve.
- Initializer binding windows (HF-938). The loader supplies entry bindings. A
  synchronous writer can invalidate an own global only at an operation that
  can reach it between the binding and its read. SSA keeps explicit writes,
  including star bindings, separate from arbitrary callbacks. A source import
  that only acquires names already published by the running initializer cannot
  run that initializer again. A suspended provider can expose its public prefix
  before its final export list. Unknown calls, hooks and unproved imports keep
  the callback premise. A function entry gives no corresponding guarantee for
  globals established earlier. Python gives no order for asynchronous writers
  such as another thread, a signal handler or a finalizer. The execution in
  which they have not yet run is valid and the compiler may choose it. This is
  a refinement, not a subset change.
- C3, initializer calls and publications (HF-938). A direct zero-argument local call can
  activate a function with the captured globals reaching its callee read. Its evaluator and
  nested scopes belong to that call. An unresolved loader or callback keeps the import at runtime.
  A from-import used as a callee can also carry a module-qualified candidate from its provider's
  normal exit. The publication retains its initialization-order, resolver and mutation obligations.
  Import-cycle membership comes from one strong-component decomposition of the admitted graph.
  Reexports now propagate possible declarations through demanded provider members. Each
  intermediate from-import retains its own unresolved binding. Member demands and exit
  origins meet once per pair in one solve generation. Two disjoint joins cover old demands
  with new candidates and new demands with all candidates. The discovery certificate proves
  this set equality, and the Rust tests compare dispatch with the Cartesian product across
  arrival orders. On SQLGlot 30.24.0, the package's `diff` export led to the declaration
  in `sqlglot.diff` at line 67, in agreement with isolated CPython.
- C1 construction at the current C3 semantics (2026-12-01). SSA forwards a sole
  reachable predecessor in forward control flow, then lays each value directly into its
  event's interval in reverse postorder. The standard-library oracle also compares that
  schedule with a reference sort, including ties and exception edges. Eight interleaved
  runs per build on the same 184 SQLGlot sources, macOS arm64, release-fast, one thread,
  measured median table construction of 399.91 ms before and 314.43 ms after. Median
  process peak RSS was 208.09 and 158.15 MiB. Blocks stayed at 40,624 and SSA values
  fell from 3,229,951 to 2,959,717. These measurements cover the crate's table builder.
- C2 now projects the metadata of an explicit globals dictionary with proved keys on
  absolute import calls. It also keeps positional source provenance for compatible
  immutable tuple alternatives. SQLGlot's full 10,665 selected scans and the five-import
  corpus's 777 agree on imports, bindings and import sites. Of 10,306 SQLGlot owner scans,
  10,298 agree on conditional call imports and 10,288 on demands. Two remaining
  demand differences concern SQLGlot's DNF normalization. CPython distinguishes the
  positions of the two member reads when the expression classes swap across branches,
  while the Python analysis merges both positions.
- C1–C3 now record truth conversion as a Python effect on both normal and exceptional
  paths. Specializing an initializer call across that effect requires a proof that
  conversion is inert. Both sides of the performance comparison implement this rule.
  Scope CFGs assign stable names eagerly. The module builds SSA immediately and each
  nested scope builds its SSA on first demand. SSA stores phi operands in a scope-owned
  array and indexes writes and deletes by captured variable. An analysis of 70,137
  capture lookups on the SQLGlot replay found that the previous implementation scanned
  2,497,817,101 SSA values to retain 11,068 results.
- Forcing every SSA on the same 184 SQLGlot sources took 316.98 ms before and
  159.97 ms after these changes (median of eight alternating-order pairs, release-fast,
  one thread). Peak process RSS fell from 158.70 to 107.78 MiB. Both produced 40,656
  blocks and 3,086,027 values. In a separate three-pair experiment isolating lazy
  construction, 359 actual initializer scans demanded 3,858 of 21,936 scope SSAs.
  Initializer replay fell from 8.69 to 7.98 s. The median first access to a demanded
  owner rose from 210 to 237 µs on 141 sources.
- Complete Rust scan replay fell from 0.830 to 0.437 s for the five-import recording
  (four pairs) and from 24.63 to 14.75 s for SQLGlot (three pairs). Each run checked
  the same selected rows. All exposed field counts and the multiset of reported
  discrepancies matched between builds. The SQLGlot process peaked at 3.04 and
  2.91 GiB respectively, including the recording reader. These measurements cover
  the Rust discovery workload before the public owner transfer.
- Historical vectors, not a specification: 783 five-import and 10,673 SQLGlot scan vectors recorded from the Python
  implementation, identical across hash seeds.

### Resident binding for demanded function bodies

The public module-graph query can reuse a source and its binding result inside
the build's Rust frontend process. Syntax admission retains the exact target and
source generation in an `Arc<ProgramSource>`. A demanded body builds its immutable
module tables on first access. Queued bodies from the same source can share the
initializer solve even when the worklist alternates between modules.
The previous single slot evicted a live fixpoint on every source switch.
Each operation now owns at most one ordinary fixpoint per reached module.
A module index selects a candidate. The source generation, policy inputs
and observed callback reads must still agree. Contextual argument values
remain separate solves. Compare [rustc queries](https://rustc-dev-guide.rust-lang.org/query.html)
(MIT/Apache-2.0) and the hybrid incrementality paper above. Reordering
the demand queue cannot prove that an earlier module is finished.

A changed file triggers digest validation against the caller's
snapshot. A weak reference allows a withdrawn or superseded source to be released.

#### Archived owner transfer experiment

The following transfer measurements describe the earlier scanner. Protocol
63 retired that queue and its persistent records. These counts are historical
and cannot be used as current CLI counters.

A transfer contains the owner’s declaration, result provenance, calls, argument
facts, contents, conditional runtime-import plans, and demands. The scanner admits
call-free bodies and a bounded family of straight-line calls. General imports,
file-loader aliases, reflective or unresolved namespace writes, and additional
runtime obligations use the existing complete scan. The Rust read set records
foreign slots and whether the projection consulted guarded activations. A result
survives a premise edit only while these answers and its remaining inputs agree.
The persisted transfer uses the ordinary import-scan record and alias store.
Its typed encoding binds the source, owner and arguments, parser, target,
selection and producer to the record.

The archived SQLGlot 30.24.0 TPC-H driver targets Python 3.15 and prints
`spark_sql`. The current benchmark driver prints `spark`. CPython 3.15.2
produced 58,114 bytes for the archived driver. The current driver produced
58,110 bytes and exactly matched `tests/benchmarks/apps/oracles/sqlglot_pipeline.json`.
The parsed and optimized trees and the Spark SQL text agree across both drivers.
Full-record differential tests matched every field on the 3,664 admitted
SQLGlot owner scans out of 10,306 recorded, including 1,294 with conditional
import plans, and 296 out of 737 five-import owner scans.

A pair of public Cranelift dev builds used the archived driver and fixture,
separate empty application caches, admitted release compiler hosts, and
separately materialized dev-fast `stdlib_full` runtime products. The control
included the shared tables at `2778a173e0`. The resident candidate also
included the conditional-call scan at `67f3e75187`. Both processes ran on a
shared host with concurrent compiler and proof jobs.

| Public SQLGlot measurement | Python binding | Resident candidate |
| --- | ---: | ---: |
| Python binding analysis calls | 12,874 | 9,170 |
| Python source scans | 10,685 | 7,009 |
| Full import-scan payloads constructed at discovery completion | 10,685 | 7,009 |
| Source demand drain invocations | 17,849 | 17,849 |
| Discovery | 236.86 s | 217.73 s |
| Complete module graph | 242.44 s | 224.27 s |
| Backend preparation | 68.49 s | 127.85 s |
| Closed build wall time | 533.94 s | 589.10 s |
| Child CPU | 767.52 s | 773.17 s |
| Peak process-tree RSS | 8.17 GiB | 7.46 GiB |

Discovery consumed 3,432 of 3,595 nonempty Rust transfers. Every one of their
1,889 distinct module, owner and argument coordinates appears in the final
demanded graph. The public run sent 1,961 owner requests, received 14,303,786
bytes, performed 168 initializer solves, and reused every syntax parse. Both
builds produced the same complete source authority and image closure with
181 modules, 5,713 argument-qualified owners and 2,822 read callables. Of
723 distinct deferred bodies entered under CPython in the application and
SQLGlot sources, 715 appear as demanded bodies. Eight more lambdas in
`sqlglot.typing` appear as read callables. CPython executed 105 distinct bodies
served by the resident transfer.

Both native executables were 137,744,952 bytes and matched the archived
CPython output byte for byte. All eight file-backed application sections,
13 runtime image sections and six stdlib image sections matched across the
pair. The complete module graph saved 18.16 s. End-to-end wall time grew
55.16 s in this build pair, including both backend preparations. The Python
cross-module demand solver still drains the value queue and deferred receiver
proofs. A separate graph-only run processed 2,958,321 values in the same
17,849 drain calls. Of those calls, 1,219 were empty. The solver processed
1,619,786 activation-only jobs, 675,028 full refreshes, 393,197 operand
deltas and 270,310 call-outcome jobs. Of 5,816,880 enqueue requests,
2,962,719 added work. The largest drain processed 260,445 values.

A second pair ran candidate first on the same public base, `d4025b6aff`.
Both used fresh application caches and checked that their immutable compiler
and full-stdlib runtime archive still matched the preceding successful native
build, including archive path and hash. The archive was 221,135,176 bytes
on both sides. The shared host also ran other workloads.

| Public SQLGlot with admitted runtime | Python binding | Resident candidate |
| --- | ---: | ---: |
| Closed build wall time | 493.11 s | 433.34 s |
| Child CPU | 591.09 s | 525.98 s |
| Peak process-tree RSS | 7.98 GiB | 10.69 GiB |
| Complete module graph | 258.15 s | 214.73 s |
| Backend preparation | 1.57 s | 7.24 s |
| Runtime setup | 0.32 s | 0.38 s |
| IR lowering | 94.15 s | 84.16 s |
| Backend subprocess compilation | 100.74 s | 87.37 s |

The named pair matched every module and owner coordinate, image closure,
file-backed app and library section, and CPython output byte. Both executables
were 137,860,600 bytes. The candidate again consumed 3,432 transfers. It sent
77,865,562 bytes
in 1,961 owner requests and received 14,303,786 bytes. Those round trips took
4.56 s. Python demand drains took 73.27 s. The lower graph, CPU and wall times
in this pair came with a 33.9% RSS increase. Source and runtime state differ
between the two pairs, and downstream timing varied with host load.

An earlier 45-module trial of the call-free family compared cold, warm, body
edit, import edit and withdrawal builds. Paired module authorities and native
sections agreed throughout. Withdrawal restored each variant’s original
executable digest. On its cold pair the transfer eliminated 141 Python
binding analyses and 141 full scan payload constructions. Opposite-order cold
pairs gave different wall-time winners.

### Runtime-selected intrinsic results in discovery (archived transfer measurements)

A selected runtime feature can guarantee that an exact intrinsic returns
`None` on normal completion. Call evaluation still tracks exceptions,
callbacks and operand release. The discovery response records the identity
bits its local solves consulted, including negative answers and reads from a
reused solve. A queued transfer remains valid across a change to the selected
mask only when those answers and its other premise reads still agree.

The December 2 macOS arm64 comparison used public control `c52f613dbc`,
native Cranelift, the micro standard library and Python 3.15. Each compiler
built each application once with a fresh application cache and again after
appending a print to the entry. Each cell lists control and candidate in order.

| Application | Cold Python source scans | Edited Python source scans | Cold build wall (s) | Edited build wall (s) |
| --- | ---: | ---: | ---: | ---: |
| Pathlib comparisons | 541 / 332 | 2 / 2 | 15.52 / 15.02 | 3.27 / 3.02 |
| JSON encoder hooks | 95 / 57 | 74 / 45 | 6.26 / 4.99 | 3.33 / 2.88 |
| Held-out ETL orders | 538 / 288 | 5 / 5 | 13.31 / 11.12 | 2.51 / 2.60 |

The complete CLI diagnostics count source admissions and consumed Rust
transfers. Their difference counts Python source scans, including runtime
support discovery. Both compilers used one initial graph pass for pathlib and
JSON, and two for ETL including one replay. The reached modules and logical
owner requests agreed in all three programs. Every shared request returned
identical fields, and the Python source scanner independently reproduced all
29 outputs observed under intermediate premises unique to one compiler.

All six candidate guests reproduced their public control's output. Pathlib
and ETL also matched CPython 3.15.2. JSON retained eight pre-existing
pretty-print differences for dictionaries whose keys were all skipped.

### Resident graph replay and source withdrawal

The compiler process batches immutable source projections and position layouts
for graph publication. An admitted scan digest binds the source, target,
module, body selection, arguments and producer. Resolution, runtime custody,
star exports and filesystem observations remain inputs to publication.
Evicted projection segments can be recomputed. Persisted graph generations
share the frontend record store's byte and age limits.

For an insertion between complete module statements, Rust authenticates the
previous bytes against the recorded digest and checks the retained syntax
nodes' nesting, order, kinds and translated ranges. Replay evaluates the
changed source under the recorded premises. It rejects newly reached import
dependencies, including those reached through a rebound call. A withdrawal can
recover a historical graph after the current sources, resolver topology and
query premises validate.

Function-body edits can retain an owner across changed end coordinates. Both
source generations are authenticated UTF-8 bytes with LF line boundaries. Python
retains local project owner sources up to 1 MiB, and the Rust splice reader
enforces its 64 MiB hash budget. The physical header stays intact, including
its closing line. Inside an edit, only a unique, byte-identical load of a
name subscription and its two name operands at the same coordinates can
retain a source witness.

Before the cut, persisted Python replay compared the complete result digest
for each changed query, reattached the typed writer witnesses to revalidated
coordinates and rechecked resolver topology and source leases before
publication. The resident Rust settled-program store
rechecks its positive and negative catalog reads and consulted source leases
on reuse.

The query list and digest table record observations in traversal order.
The digest seals that transcript for content-addressed storage. The SQLGlot
retained/fresh graph comparison found 11 reordered rows in an identical
multiset of 51,167 dereferenced query-answer pairs. Graph qualification also
covers writer withdrawal, restoration and a held-out provider. Ordered
graph and registry inputs and linked-artifact reproducibility have their own
product checks.

An archived macOS arm64 SQLGlot application run used the same compiler
fingerprint for the original, edited and withdrawn sources. The dev Cranelift
executables matched CPython 3.15 in all three cases. The 29-byte entry edit
took 58.88 s, with 1.22 s in graph replay, 0.48 s in publication and a peak
process-tree RSS of 3.78 GB. Withdrawal took 12.10 s, with 1.09 s in graph
replay and 2.07 GB peak RSS. Both operations avoided the general discovery
solve. The original build took 749.27 s, including 207.15 s of discovery.
These measurements follow one application cache through successive revisions.

The native demand solver propagates admitted callable origins, argument
bindings and finite strings to reachable owners. Its archived SQLGlot
comparison recovered 161 of 181 module keys and 4,653 of 5,713
argument-qualified owner keys. Complete cold discovery still requires the
general solver for unresolved calls, class effects and runtime reflection.

## Phase 3 progress

- S1 installs the native `molt` executable and S2 makes v19 MessagePack the build-record format.
  S3 moves replay to the launcher and keeps the Python writer on the same generated schema.
  A POSIX hit returns before the interpreter starts. On the five-import native Cranelift dev
  checkpoint, 20 interleaved samples per side measured 421.78 ms to 16.17 ms median wall time.
  The [build-record design](build_early_cutoff.md) records the proof scope and remaining latency
  work. The Windows port remains under HF-1040.

## Invariants

- One implementation per query; deletion lands with replacement.
- One typed build request drives the Rust compiler. The admitted source revision
  and typed bodies remain inside it through code generation and publication.
- Every open row touching a migrated phase is closed or explicitly owned when the phase lands.
- A migrated query preserves its observable contract across the stdlib closure and
  benchmark corpus. Use CPython as the language oracle. Compare internal
  artifacts only to locate a changed result, never with the donor's. The acceptance gate checks the
  compiled behavior and the active boundary contracts.
- One typed boundary schema, generated from one source for both sides.
- A semantic correction has a CPython witness and an executable differential on each affected
  product target. Performance-only changes preserve the supported program behavior.
