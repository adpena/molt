# Standard library provider and lowering plan

**Status:** Active
**Owner:** stdlib + runtime + tooling + frontend + tests
**Scope:** Pinned CPython sources, C providers, and qualified native and WASM execution across the admitted Python targets.

## Mission
Drive Molt to a strict stdlib posture where:
1. every required stdlib module/submodule is canonically present,
2. every required behavior is implemented: intrinsic-backed where the runtime must own it, or compiled from Python source (`python-compiled`, spec 0016), with explicit fail-fast for unsupported dynamism,
3. CI enforces no silent fallback paths and no coverage regressions,
4. native + wasm behavior moves in lockstep for covered semantics.

## Closed-world stdlib (architecture)
Molt compiles the stdlib with the user program as one closed world. This section owns how; the
gates below enforce coverage.

The [CPython provider and toolchain artifact design](stdlib_source/design.md)
records the landed Python 3.15 target admission and the open source migration.
The release producer captures pinned sources and qualified generic objects
for installed demand-driven compilation.

Owner decisions, 2026-11-16: "We primarily care about supporting the latest minor
version" for the first release; supporting more minors "will involve a lot of
minutiae" and comes later. Python 3.15 is the default and only Tier 1 Python;
3.12–3.14 remain buildable and tested Tier 2. A migrated family can gain an
older-target provider after exact matching-source qualification. An import
with no admitted provider receives a source-availability diagnostic. "Some of
the asyncio and related tests have caused out of memory and crashed my computer
in the past, and we don't want that to happen." The linked design records the
binding two-job, 6/24/48 GiB limits, timeouts and isolated spinning-loop procedure.

1. **One source of semantics.** A module CPython ships in Python compiles from CPython's pinned
   `.py` source captured in the toolchain payload (3.15 for v1), with small provenance-pinned
   patches only for explicit verified-subset rules. A C module or accelerator uses one
   qualified source-rebuilt extension or a Rust provider with thin Python glue. A
   Molt-authored Python rewrite of a Python module is a defect: a second semantics that drifts (2026-11-09 audit: 142 rewrites and 261 stubs;
   `asyncio/__init__.py` is 2,153 Molt lines where CPython ships 47).
2. **Part of the program.** Whole-program reachability spans user code and the stdlib. It keeps
   unreachable providers and members out of the build. Cross-module inlining and typed
   specialization consume the same facts when correctness and cost justify additional work.
3. **Summaries, not reanalysis.** Each module gets a content-addressed interprocedural summary
   (effects, return types, written globals and attributes, init purity). Whole-program analysis
   reads summaries, so a no-change rebuild stays at the Cargo, Go and uv bar.
4. **Build-time initialization.** Persist values whose allocation and effects
   are proved safe to move into the image heap. The executable retains
   interpreter-local mutable state and observable initialization in source
   order. The whole-program literal pool is the first step.
5. **Target facts are constants.** `sys.platform`, `os.name`, `sys.version_info` and capability
   flags are fixed per target plan; their branches fold, and code for other targets never compiles.
6. **Static binding.** An intrinsic is bound by typed id, never by name. A simple operation (len
   of an exact list, isinstance on an exact type) is a late-TIR expansion every backend inlines; a
   runtime call is kept for real work.
7. **One source, reusable objects.** Development and release builds use the same summaries and
   can link qualified generic objects. Release profiles can specialize selected reachable bodies
   under measured cost bounds. Full-program stdlib specialization remains a longer-term goal.
8. **Imports resolve at compile time.** A module object exists at run time only where the program
   reflects on it; module namespaces are static cells.

### Package source ownership (HF-1166, 2026-12-14)

Of 36 Python root packages in the 3.15.2 inventory, 35 have SDK overlay
initializers. Only one matches the target bytes. Two match earlier pins and 32
have unknown provenance. Four of 54 packages including subpackages lack an
overlay initializer, two match the target and 48 differ. These counts describe
initializers. Individual children can have different providers.

Compare the overlay at c153e2e4d5 with each available pinned Lib initializer.
SHA-256 decides equality. Nearest minimizes line insertions plus deletions
(two lengths minus twice the longest common subsequence). List all ties.
A nearby release does not establish provenance. Missing files have no distance.
Exclude the local 3.12.16 ctypes and ensurepip copies from the distance
calculation because their bytes differ from the pinned hashes.

| Package | Initializer state | Nearest verified release | Edits |
| --- | --- | --- | ---: |
| `_pyrepl` | modified or unknown | 3.13.18, 3.14.10, 3.15.2 | 63 |
| `asyncio` | modified or unknown | 3.12.16, 3.13.18 | 1716 |
| `collections` | modified or unknown | 3.12.16 | 1652 |
| `compression` | modified or unknown | 3.14.10, 3.15.2 | 7 |
| `concurrent` | modified or unknown | 3.12.16, 3.13.18, 3.14.10, 3.15.2 | 9 |
| `ctypes` | modified or unknown | 3.13.18 | 740 |
| `curses` | modified or unknown | 3.12.16, 3.13.18, 3.14.10, 3.15.2 | 111 |
| `dbm` | modified or unknown | 3.12.16 | 193 |
| `email` | modified or unknown | 3.12.16, 3.13.18 | 43 |
| `encodings` | modified or unknown | 3.12.16 | 91 |
| `ensurepip` | modified or unknown | 3.13.18, 3.14.10 | 271 |
| `html` | modified or unknown | 3.12.16, 3.13.18, 3.14.10, 3.15.2 | 308 |
| `http` | modified or unknown | 3.12.16 | 264 |
| `idlelib` | modified or unknown | 3.12.16, 3.13.18, 3.14.10, 3.15.2 | 80 |
| `importlib` | modified or unknown | 3.12.16, 3.13.18, 3.14.10, 3.15.2 | 130 |
| `json` | modified or unknown | 3.12.16 | 616 |
| `logging` | modified or unknown | 3.12.16 | 2945 |
| `multiprocessing` | modified or unknown | 3.12.16, 3.13.18, 3.14.10, 3.15.2 | 287 |
| `pathlib` | modified or unknown | 3.13.18 | 842 |
| `profiling` | no overlay | — | — |
| `pydoc_data` | same | 3.12.16, 3.13.18, 3.14.10, 3.15.2 | 0 |
| `re` | modified or unknown | 3.12.16 | 922 |
| `sqlite3` | modified or unknown | 3.14.10, 3.15.2 | 85 |
| `string` | modified or unknown | 3.15.2 | 404 |
| `sysconfig` | modified or unknown | 3.15.2 | 402 |
| `tkinter` | modified or unknown | 3.12.16 | 6015 |
| `tomllib` | modified or unknown | 3.12.16, 3.13.18, 3.14.10, 3.15.2 | 673 |
| `turtledemo` | modified or unknown | 3.12.16, 3.13.18, 3.14.10, 3.15.2 | 42 |
| `unittest` | older | 3.12.16 | 0 |
| `urllib` | modified or unknown | 3.12.16, 3.13.18, 3.14.10, 3.15.2 | 6 |
| `venv` | modified or unknown | 3.12.16 | 615 |
| `wsgiref` | modified or unknown | 3.12.16, 3.13.18, 3.14.10, 3.15.2 | 25 |
| `xml` | older | 3.12.16, 3.13.18, 3.14.10 | 0 |
| `xmlrpc` | modified or unknown | 3.12.16, 3.13.18, 3.14.10, 3.15.2 | 7 |
| `zipfile` | modified or unknown | 3.12.16 | 2699 |
| `zoneinfo` | modified or unknown | 3.12.16 | 100 |

The nearest data dependencies are **json**, **re** and **logging**. Both flagship app drivers import
json directly. SQLGlot's helper imports re and logging, and its parser imports
re. No Python file in these three 3.15.2 package trees declares a lazy import.
Their dependencies do. For example, json.decoder reaches re, then functools,
then collections. Logging imports traceback. Both collections and traceback
use explicit lazy imports (HF-1164). Source selection and deferred execution
therefore precede the concurrency work in the blocker-first order.

The 3.15.2 audit across 952 providers, before (62bbc7be56) and after
admitting 17 further encodings, gives 39 → 39 intrinsic-backed, 164 → 163
intrinsic-partial, 347 → 349 Python-compiled and 376 → 375 stubs. Intrinsic
support stays at 26. Audit verified sources alongside overlays. Of the 1,298
deleted encoding-file lines, 72 were the Punycode rewrite, 21 the generated
code-page stub and 1,205 copies matching 3.12.16 after stripping docstrings,
splitting grouped imports and comparing normalized syntax. These are file
counts by origin, without attributing all upstream lines to local authors.

### Source-first progress (HF-1166, 2026-12-14)

The provider landing `85c2c792f837` admitted the selectors source. On
`38a93059f7` the generator binds 70, 70, 71 and 71 upstream receipts to
3.12.16, 3.13.18, 3.14.10 and 3.15.2 respectively. The release index
unifies ordinary, core and runtime support selection without moving a
provider. The five-program module and byte comparison remains required.
The 39 unprovided Python identities on 3.15 are a separate measure from
the SDK rewrites. HTTP still uses the SDK copy.

At `6e6a9896a8`, the SDK contains 882 Python files. Of 654 paths shared
with pinned Lib, five match byte for byte. The other 228 SDK paths require
a C-provider or private-support decision. In the selectors landing,
`selectors` moves from intrinsic-backed to Python-compiled (39 to 38 and
349 to 350 respectively). Partial, support and stub counts stay at 163,
26 and 375. This audit classifies implementation shape. For example, the
`socket` rewrite still counts as intrinsic-backed and its `_socket` provider
is partial. Native and WASM qualification remain separate.

On molt-linux, runs `1bb5af9a` and `acd04135` at that base measured CPython
3.15.2 revision `5e58eaad`. Every Lib source was selected as upstream Python,
parsed, scanned for imports and offered to the imported-module frontend
independently. The combined source digest covers all 2,060 files. Peak
reported worker RSS was 409 MiB under the 6/24/48 GiB limits with two workers.

| First outcome | Production | Test trees including idle_test |
| --- | ---: | ---: |
| Lowered a standalone module | 666 | 1,325 |
| Explicit lazy import refused | 27 | 30 |
| Invalid input under pinned CPython too | 0 | 5 |
| Compiler lost a binding's code slot | 0 | 3 |
| Unsupported annotation expression | 0 | 2 |
| Restricted for-target or annotated assignment | 0 | 2 |

A standalone lowering does not establish that the program links or runs.
Take the least fixed point of each root's direct, unconditional top-level
imports and package parents. Count a root once per cause, even through cycles.
Of 693 production roots, 422 reach explicit lazy syntax and 258 encounter
neither it nor a known stub for a C module. Those 258 still need executable
proof. Conditional imports, calls into partial providers and lookups by
attribute can require more work. The counts include platform-specific
modules, so a Windows dependency alone does not justify a Linux provider.

| C provider currently a stub | Production roots reaching each | Roots with only this measured blocker, per provider |
| --- | ---: | ---: |
| _sre | 339 | 0 |
| _curses | 11 | 4 |
| _remote_debugging | 8 | 0 |
| termios | 5 | 3 |
| _interpqueues, _interpreters, _winapi, mmap, msvcrt | 3 | 0 |
| _zstd | 2 | 2 |
| _dbm, _gdbm, _symtable | 1 | 1 |
| _curses_panel, _overlapped | 1 | 0 |

All 339 roots reaching `_sre` also reach lazy syntax. Fixing lazy imports alone
removes the last measured blocker for 79 roots. Pinned selectors imports
collections, and socket reaches collections through functools. Neither file
itself declares a lazy import. Resolve these import dependencies once for
every consumer, then qualify the concurrency substrate in the order below.

**Failure impact, 2026-12-15.** Of the 573 native failures on the control,
19 lacked a usable oracle and 321 had a Python source owner. Joining those
321 with the pinned reachability census gives the following disjoint counts.
The second row includes siblings in each package and still counts programs.
A clear cell means the census found no blocker. Only a differential can
establish a match.

| Scope | Clear | PEP 810 only | PEP 810 and `_sre` only | Other blockers present |
| --- | ---: | ---: | ---: | ---: |
| Required imports | 50 | 39 | 213 | 19 |
| Whole package | 22 | 5 | 204 | 90 |

Every one of the 219 required closures reaching `_sre` also needs PEP 810.
The first runtime witness, `_colorize`, is among the five whose only observed
package blocker is deferred initialization. For the next joint blocker,
`re/_compiler.py` in the pin supplies code words and capture metadata to
`_sre.compile`. The current `molt_re_compile` in
`runtime/molt-runtime-regex/src/regex/compile_api.rs` takes pattern text and
flags. Re-parsing the text there would discard the source compiler's decisions.
The C provider must consume the release's program representation and preserve
its validation, capture and error contracts. See HF-1164 and HF-1166.

**Native cost controls.** Runs `d7389c06` and `4be792ea` on molt-linux at
`6e6a9896a8` used LLVM dev, full stdlib and CPython 3.15.2. Both executions
of each executable matched the oracle. Counts describe the build graph.
Peaks are sampled process-tree totals. The SDK control includes the existing
migrated providers.

| Program | Modules | Cold / ready seconds | Cold / ready peak KiB | Executable bytes |
| --- | ---: | ---: | ---: | ---: |
| Hello world | 26 | 31.467 / 4.813 | 2,123,772 / 769,540 | 395,200 |
| Import json | 27 | 20.810 / 3.497 | 2,157,944 / 344,460 | 403,856 |
| Import re and collections | 41 | 40.232 / 4.783 | 2,304,796 / 389,100 | 667,680 |
| SQLGlot pipeline | 181 | 592.726 / 15.792 | 6,871,012 / 1,344,192 | 69,787,200 |
| parity_modules | 47 | 31.396 / 3.763 | 2,313,920 / 399,408 | 834,600 |

**Release index check, 2026-12-15.** On molt-linux, run `14ed5e38`
compared `38a93059f7` with `ee5ef740c3` using LLVM dev, full stdlib
and one batch process per arm. Both arms reproduced the five module
counts and executable sizes above. Every executable SHA-256 agreed
across arms and all ten executions matched pinned CPython 3.15.2.
The comparison measures output equality. The times above belong to
the earlier control. No rewrite changed custody in this check.

**Pinned overlay measurement.** Run `d85b39bc` used the same base, host,
flags, limits and five inputs. The probe selected pinned Python for ordinary
discovery, bootstrap and runtime machinery, checked every selected path and
digest and retained the SDK's C providers. Both attempts exited 2 for every
input. These are times to refusal and planned counts. No program produced
a binary or a successful warm build.

| Program | Planned / upstream | Cold / retry seconds | Cold / retry peak KiB |
| --- | ---: | ---: | ---: |
| Hello world | 253 / 180 | 174.635 / 51.193 | 2,317,096 / 1,739,856 |
| Import json | 253 / 180 | 124.648 / 52.444 | 2,297,696 / 1,708,664 |
| Import re and collections | 253 / 180 | 128.430 / 34.375 | 2,302,268 / 1,705,420 |
| SQLGlot pipeline | 342 / 184 | 576.018 / 349.350 | 5,464,664 / 4,892,036 |
| parity_modules | 253 / 180 | 205.391 / 50.689 | 2,314,680 / 1,713,896 |

All five captured diagnostics ended after 59 or 60 timed frontend visits
with `_colorize`. Its standalone probe refuses explicit lazy import at
line 7. The hello graph includes 15 modules requiring PEP 810. Its entry
reaches only itself, but eight required core roots reach 242 modules.
The runtime import closure overlaps those and reaches 231. For the two
small import programs, the entry alone reaches 251. Demand must therefore
distinguish a module's availability from its initialization and the callable
bodies actually used, for both bootstrap and application imports. Measure
again after lazy syntax and body reachability are qualified. Preserve the
finite image closure of every deferred edge. No deletion is justified by
standalone lowering or by these failed builds.

**Poll provider, 2026-12-14.** At 7f3e2bad35 native passed 21/21 select and selectors
programs. Linked Wasm passed 4/21. Sixteen programs read a missing poll mask and
one compared host-specific backend availability. Publish the full guest mask
set with poll. Only abstract readiness bits cross the host boundary.
[CPython 3.15.2 selectmodule.c](https://github.com/python/cpython/blob/v3.15.2/Modules/selectmodule.c)
(PSF) groups poll and its constants. [wasi-libc](https://github.com/WebAssembly/wasi-libc/blob/main/libc-bottom-half/headers/public/__header_poll.h)
(Apache-2.0 with LLVM exception) separates priority from write readiness.
[WASI portability](https://arxiv.org/abs/2206.12888) motivates checking the guest ABI.
Copying host mask numbers would alias priority and write on this target.

At `c7def87e70`, linked Wasm passed 15/21 with zero skips (run
`7586e65e`). Poll import, read and write checks now run. Two comparisons
expect Linux epoll and four call Thread.start. [Host capability policy](../../security/host_capabilities.generated.md)
limits epoll to native Linux and thread creation to native targets. Leave
those six comparisons open until target-specific expectations are settled.

### Discovery and summaries (HF-938; owner approval 2026-11-20)

**Measured problem** (2026-11-20, macOS arm64, fresh cache, `import os, sys, json, re,
collections`): cold module-graph discovery takes 23.1 s and warm takes 3.3 s for 41 modules.
- 100 whole-module binding fixpoints cost 15.9 s (69%).
- 26 modules run their fixpoint 2-8 times, about 9 s (40%) in all. Each rerun follows a premise
  revision (`opaque_activation_sources`, `foreign_namespace_writes`) as discovery finds more
  writers. Then a replay runs again under the settled premises (HF-926).
- The early cutoff (`ScanPremiseReads.unchanged_under`) reruns the fixpoint to verify, so it saves
  only import collection.
- A scan record's key digests the whole frontend. Any compiler edit voids every stdlib record.
  The scan producer's static import closure is 477 files: the eager `molt.frontend` package
  import, and 219 CLI modules.

**Cause.** Discovery runs the precise proof to answer a reachability question, then repeats it
per premise revision.

**Design.** Each stage lands on its own, with its measurement.

1. *Stdlib summaries are a toolchain artifact.* The stdlib is fixed per toolchain and target. The
   release build computes each stdlib module's scan summary once and ships it, content-addressed
   by source digest, target plan and analysis schema. A user's cold build then analyzes only user
   modules. This is item 3 above applied to discovery, and GraalVM Native Image's build-time
   initialization applied to analysis.
   Source request records address the captured bytes, parser, target, package role and premise.
   Relative source requests stay symbolic in the record. Graph completion resolves them against
   the current package and filesystem, so byte-identical source can reuse requests after relocation.
   Release staging now builds the namespace syntax portion for each supported Python target from
   the sealed stdlib sources. The installed compiler manifest binds the artifact's bytes. Each
   row is selected by source digest, target, and package; its canonical AST digest and producer
   identity must match before it can supply the syntax-only namespace summary. The proof still
   refines those writes against binding facts for the importing program.
   The same archive carries source requests for stdlib initializers under a closed premise
   that allows package child bindings. It uses the same key and codec as the writable scan
   cache, including the exact parser, target plan and namespace premise. The importing program
   completes admitted requests against its own topology. A revised premise or a demanded body
   can still require binding analysis.
   On the five-import workload, the installed archive leaves 790 deferred stdlib scan requests.
   Twelve already use the release activation premise. Holding other inputs fixed and clearing
   the opaque-activation set left 523 of the other 778 raw request projections identical.
   Changes include source demands and value summaries. Shipping a single
   concrete body result would therefore leave many requests to solve on the importing machine.
2. *Reachability is separate from proof.* Discovery's edges come from a syntactic import scan
   (milliseconds per module, parallel, cached by source digest). Only dynamic import sites (the
   import callables, `__import__`, `importlib`) consult the binding facts. The precise fixpoint
   runs once per module, under its settled premise, where lowering needs it. This is the shape of
   the Go, Zig and rustc module graphs.
   Entry-driven demand can identify the callable and argument facts an analysis needs before visiting
   its transitive library bodies. The transfer still needs Molt's existing custody for writes and
   unresolved calls. [JARVIS, §III](https://arxiv.org/abs/2305.05949)
   A module scan now captures syntax-only namespace writes before binding analysis. The binding
   core reads the package-independent own names from this capture, and discovery refines the
   package-relative foreign writes against the binding results. Both use the same admitted AST.
   Under HF-926, a replay can have no settled premise. If an import reaches the only writer that
   invalidates its own resolution, including and excluding that writer alternate. Discovery
   currently retains the accumulated graph in such cases, including earlier publications from a
   continued invocation.
3. *Parametric summaries.* A module's scan summary is a function of its premise inputs: the
   foreign writes and the exposed functions it reads, as logged by `ScanPremiseReads`. The global
   fixpoint iterates over these small summaries and never reruns a module fixpoint. This is
   assume-guarantee composition, as in IFDS/IDE (Reps, Horwitz, Sagiv 1995) and Datalog solvers.
   The binding core records whether any member of each queried activation group is opaque.
   A different activation set can reuse that core when every consumed answer holds and the
   source and all other flow inputs match. For example, an enclosing function and its closure
   can supply the same proof of a foreign activation namespace. Its import projections use
   that core's facts, the module context and the
   discovery mode, so equivalent flow inputs also share strict and discovery projections. A
   missing activation set keeps its own cache key. Within one discovery operation, a revision
   can resume from a deferred-job boundary if the source and other flow inputs match and every
   opaque-activation and argument answer read by that prefix still agrees. The completed
   jobs identify the parameters that can have read an argument. A revision to a pending job
   leaves the prefix reusable. The checkpoint shares immutable state, copies the scope and
   history owners before resuming, and retains a bounded amount of recent work.
   Small modules can retain the completed initializer and early deferred boundaries.
   The initializer and deferred jobs keep their transfer state. Resolving deferred effects
   projects immutable binding facts from that state, so a later premise can reuse the
   transfer without inheriting a previously resolved effect. A deferred replay starts from
   a boundary whose activation and argument reads still hold.
   When only deferred jobs read changed activation answers, discovery can refresh an
   independent job from its immutable entry environment. The job records the fact keys
   it reads and writes. A job that modifies an earlier lexical owner, adds deferred work,
   or reads an earlier transfer's facts requires the ordinary prefix solver. Refresh
   publishes changed keys only when later jobs have no dependency on them. The revised
   raw facts then pass through the same deferred-effect projection as a full transfer.
   Discovery records this dependency log once per source during a graph operation.
   A revision can also reuse an initializer's recorded state when new foreign names do
   not change its consumed lexical or metadata facts. A change in frame-local exposure
   can reuse it only when the initializer's scopes and borrows are unaffected. New
   callback slots retain stable physical identities for subsequent transfers and enter
   their canonical position in the projected scope layout. Deferred jobs still run
   under the revised premise, and the exact source solver handles a refused initializer.
   Lookup for a queued body's input bindings is recorded separately from initializer
   execution. When a newly admitted slot changes only those inputs, discovery refreshes
   them from the original definition state. Jobs with merged definition states or changed
   lexical inputs keep the exact source solve.
   Concrete foreign-write revisions can also reuse the initializer when the source's own
   reflection already exposes its callback namespace. In that case both premises use the
   same open callback domain. The explicit `__builtins__` writer, observed activation
   answers and relevant frame-local exposure must still agree.
   The bounded revision cache can keep one continuation after the first initializer
   statement. Its witness covers the completed statement, and the continuation retains
   the interpreter's abstract completion and lexical observations. A failed full-initializer
   reuse can then resume at the second statement under the new premise. This skips rebuilding
   the initial scope while leaving the rest of the initializer to the canonical transfer.
   A scan can reuse the transfer after adding a foreign writer for a module slot no executed
   transfer looked up or allocated. The scan still projects the slot into the complete layout
   and records its possible presence if a callback expired the namespace by module exit.
   Reuse requires the same consumed activation answers, the same remaining policy and the same
   module-wide expiry behavior. Other foreign-write changes and changed answers before any
   saved boundary start analysis from the source. The whole-graph transfer-summary solver
   remains open.
   A body scan records the explicit global and nonlocal declarations it uses to recognize
   publication. Changes to unrelated slot layout leave that declaration projection reusable.
   Transfer outputs include namespace writes and source demands because callers can observe either
   before a body returns. On an input revision, a stable output can preserve dependent results.
   From-scratch graph and scan equality is the acceptance check for demand-driven execution.
   [Demanded Abstract Interpretation, §§4–6](https://arxiv.org/abs/2104.01270),
   [Interactive Abstract Interpretation, §3](https://arxiv.org/abs/2209.10445)
4. *Iteration order.* Premise propagation visits writers before the modules they write, in a
   weak topological order of the write graph (Bourdoncle 1993). Revisions then reach a module
   once per strongly connected component, not once per discovered writer.
   Use the write graph for scheduling once its edges are known. A convergence boundary belongs
   at each cyclic component exit, including nested components. A graph revision can add a writer
   edge and require scheduling that component again. [Deterministic Parallel Fixpoint Computation, §§4–7](https://arxiv.org/abs/1909.05951)
   Revision waves now group known active writers and receivers by component. A component
   waits while an ancestor component has pending revisions. A new admission or demand can
   change the order before the next wave. Unrelated components keep the same batch, and the
   convergence check still covers writes through unknown receivers. For revisions within a
   cycle, remove its already evaluated head and settle its nested components before revisiting
   the head. Dependent components wait for the outer exit. A consumer known to escape a callable
   is also an opaque-activation premise producer for the defining module. The revision order
   includes that dependency. An active writer with an unknown receiver can affect every module,
   so a pending revision for that writer participates in the order for all admitted receivers.
   The summary solver remains open.
5. *Incremental records.* The scan producer becomes a leaf of `compiler_analysis` with no CLI
   imports, and the `molt.frontend` package import becomes lazy (PEP 562). Each record kind is
   keyed by its producer's own import closure, so a frontend edit keeps scan records valid.
   The import-scan fingerprint now covers the scan producer's 32 Python source dependencies,
   the source decoder and the record codec. The import walk includes function-local imports
   and rejects dependencies on CLI or frontend code. A real store test keeps a scan after
   changing frontend bytes and invalidates it after changing a binding producer. See
   [Frontend semantic fingerprint](../../../../design/frontend_semantic_fingerprint.md).
   The production entry and materialized import plan also carry an operation-local typed
   query closure. The outer scan admission records completed results for fresh, persisted
   and precomputed scans, including runtime-catalog custody. A proven premise cutoff also
   records the reused result under its newly admitted premise. Equivalent semantic queries
   share one result while retaining their admission kinds; namespace premises, deferred
   owners and arguments, target, body selection and runtime custody stay distinct inputs.
   Materialization fences the prepared closure and its final extension through the existing
   source leases and positive/negative import-topology observations. This is capture and
   live validation. Ordinary local build records can now retain the settled graph in
   the existing immutable blob store. Replay validates the current producer, source
   identities and semantic topology, re-evaluates every query of edited sources, and
   rebuilds the active plan through the common final assembler. Changed name universes,
   demands, writers, source owners or resolution facts refuse reuse. Runtime custody
   remains exact and native artifact plans are excluded. See
   [Build early cutoff](../../../../design/build_early_cutoff.md) for publication,
   proof exclusions and the remaining atomic-save record-refresh limitation.
6. *Laziness in development.* A development build does not wait for the whole closure: it
   analyzes on demand, and the JIT lane compiles a function on its first call (no interpreter
   fallback). A release build keeps the full closed-world solve.

#### Development source-to-TIR materialization

The frontend exposes one operation that assembles the TIR closure and its declarations under
an admitted request. The source leases retain exact revisions. Target, settled namespace facts
and body selection are inputs to the lowering records. Declaration collection is eager,
including class layouts, member tables,
MROs, signatures, defaults, closure shapes and module layouts. The entry and module initializers
seed demand. Calls, value escapes, import custody and observable metadata add demands through the
source-value graph. An unresolved selection demands every eligible body in its conservative set.

When a class or instance reaches runtime, demand every body the runtime can enter implicitly.
This includes protocol methods for equality, hashing, iteration, context exit and finalization,
as well as `__init_subclass__`, `__set_name__`, `__class_getitem__`, and descriptor `__get__` and
`__set__`. Follow decorator wrappers and callables passed to runtime intrinsics or registered as
callbacks. Apply the rule through inheritance and the reachable wrapper and descriptor values.
The source solver uses class-subscription demand to select `__class_getitem__` through the
receiver's class family. Instance operations use their own protocol demand.

Produce the body, frame layout and existing function digest per demanded definition. Module
lowering keys include the current module-local body selection, its source digest, and the scoped
analysis inputs used by lowering. Concurrent callers with the same request share the result
or diagnostic. Validate declarations, demanded frame layouts, referenced definitions and
runtime symbols. Recheck the source and topology when publishing the artifact. Eager and
demanded builds use the same frontend operation.

The analysis summaries own writer and binding facts in both eager and demanded builds.
Static module cells, InitOnce constant folding, function cells (design 78 §5.9) and proven
calls use this shared authority independently of which bodies the frontend lowers.
The summaries describe declarations and every possible execution in the closed program.

A published callable can remain declaration-only while the closed graph proves that no reader
can obtain its object. A global or attribute read, escape, import selection or admitted reflection
demands its body. The declaration-only object's code slot names one shared unreachable trap.
The trap has no source body, frame layout or per-body digest. The JIT image and runner admit the
declaration and bind its slot before entry.

Qualify the closure by comparing every demanded function's
final TIR byte for byte with the eager build, along with its diagnostics. Exercise implicit entry
through each of the rules above, escaped and import-selected callables, closures, resumable frames
and concurrent first calls. Verify an unreachable body stays unanalyzed.

The first integration settles source demands during compilation and passes the TIR closure
to the existing JIT image and first-call code owner. Every runtime-visible function and launch
descriptor must have custody before publication. The runner keeps stable entries, launch
metadata and first-call native compilation. Deferring source-to-TIR work beyond launch would
require a runner-owned materializer for sealed inputs that can execute independently of the
frontend host process. The current directly executable image contract requires that independence.

Discovery owns the demand plan and shared frontend entry. The JIT lane owns `jit_pipeline.py`,
the image and runner. Measure launch and first-call latency separately.

Native and WASM AOT builds lower and assemble the closure from the same frontend
bundle through `molt.cli.backend_ir.materialize_tir_closure`. A prepared bundle owns one
materialization request. Concurrent callers receive the same result or diagnostic.
Materialization supplies the program bodies and the module, class and callable declarations.
Definition-time values remain in their enclosing initializer.

The compiler publishes the synthetic application entry functions after source and native
callables reserve their final code slots. Host and standalone initialization share the
same admitted runtime and registry inputs. The registry targets use symbolic module
slots, while textual targets receive an ordered source dispatcher. The same addressed
body receipt feeds early policy and final compilation. A pinned link owner can transfer
the completed bodies directly, leaving the CLI with their headers and digests.

The first demand selection applies to flat, undecorated synchronous definitions whose
bodies contain only plain bindings and returns. These bodies have no deferred declarations
or source calls that affect another function's entry or function-cell plan. Unresolved
namespace custody keeps the body, as do entry-module host exports. The omission leaves
the source definition's code slot, signature, defaults and source writer facts in place.
The late integration rewrite binds its function object to the runtime's shared unreachable
entry after the planners consume the original publication. Operand and label identities
are allocated per body and code slots are ordered by declaration identity.

In a native release fixture with two unread functions, both guarded executables match
CPython 3.12. The demanded build has two fewer materialized bodies. Cranelift's target-final
TIR for the demanded `live` function matches the eager build byte for byte.

**Invariants.**
- A summary is a pure function of (source digest, target plan, analysis schema, premise inputs).
- The global solve reaches the same fixpoint as today's replay: differential results and the
  emitted graph are unchanged.
- A refused or unknown dynamic import widens to today's conservative edge set, never narrows.

**Proof per stage.**
- Cold and warm discovery time for the program above and for the five slow tests (HF-938).
- Fixpoint count: target one per module.
- Graph identity against the current discovery over the basic and stdlib differential sets.

**Alternatives rejected.**
- A hand-listed narrow key: unsound, because it misses imports added later.
- Tuning the binding trie alone: it shrinks a 69% share but keeps the reruns.

## Non-Negotiable Gates
1. a required intrinsic that nothing reads hard fails (no anchors, spec 0016).
2. top-level union coverage hard fail.
3. submodule union coverage hard fail.
4. module/package collision hard fail.
5. selected/bootstrap roots must have implemented source owners; inventory does not require every optional import to succeed.
6. required runtime symbols and module custody must be admitted; ordinary Python exception behavior is qualified through API differential tests.
7. `intrinsic-partial` and `stub` ratchets hard fail (`tools/stdlib_intrinsics_ratchet.json`).
8. memory regressions in differential runs are blockers (`MOLT_DIFF_MEASURE_RSS=1`, process cap 10GB).

## Program Board
| Phase | Scope | Status | Entry Gate | Exit Gate |
| --- | --- | --- | --- | --- |
| 0 | Enforcement spine | Completed | Intrinsics audit in CI | `tools/check_stdlib_intrinsics.py` + `tools/check_core_lane_lowering.py` green |
| 1 | Core-lane closure lowering | Completed | Phase 0 complete | `tests/differential/basic/CORE_TESTS.txt` green + closure implemented |
| 2 | Concurrency substrate | In progress | Phase 1 complete | `socket` + `threading` + `asyncio` clusters green in native and wasm |
| 3 | Core-adjacent stdlib | Planned | Phase 2 complete | target families promoted to `intrinsic-backed` |
| 4 | Capability-gated long tail | Planned | Phase 3 complete | shipped compiled surface has no `stub` modules |

Specialized long-tail plan:
- Tkinter family (`_tkinter`, `tkinter`, `ttk`, dialogs) is tracked in
  `docs/spec/areas/compat/plans/tkinter_lowering_plan.md`.

## Acceptance Template (Required For Each Module Conversion)
1. Choose the provider admitted for the target. Compile the upstream Python
   source and bind any approved subset patch to its exact upstream input.
   Select one qualified source-rebuilt C accelerator or Rust runtime
   provider for a C module. HF-820 owns migration of rewritten Python modules.
2. For a runtime primitive, update its manifest and generated bindings together.
3. Keep one implementation owner; argument/error/capability handling follows its real API.
4. Targeted differential tests prove supported semantics, including failure propagation.
5. Run the complete audit once with `--critical-allowlist`; combine `--allowlist-modules` for additional selected roots.
6. Qualify native and WASM behavior and the relevant performance/size/compile-cost cells.

Source classification is an inventory, not evidence of runtime parity. Optional
accelerators may be absent when the admitted compiled algorithm has the correct
Python behavior. No host interpreter is consulted. The
[source authority](../../../../internals/source_scan_authority.md#what-source-inventory-establishes)
owns this distinction; coverage and performance require actual target receipts.

## Blocker-First Execution Order
1. Import system blockers and resolver correctness.
2. Concurrency substrate in strict order:
   - `socket` + `select` + `selectors`
   - `threading`
   - `asyncio`
3. Core-adjacent performance/semantic modules:
   - `builtins`, `math`, `re`, `struct`, `time`, `inspect`, `functools`, `itertools`, `operator`, `contextlib`
4. Capability-gated long tail:
   - import/filesystem cluster
   - data/codecs cluster
   - networking/process cluster
5. Final hardening:
   - ratchet to `intrinsic-partial == 0` and `stub == 0`

## Differential Execution Policy
Per cluster:
1. targeted native differential lane first,
2. targeted wasm parity lane second,
3. full sweep only after targeted lanes are green.

Required constraints:
- `MOLT_DIFF_MEASURE_RSS=1`
- default adaptive process/tree/global RSS guard plus adaptive child rlimit

## Weekly Scoreboard (Required)
1. intrinsic-backed count
2. intrinsic-partial count
3. python-compiled count
4. stub count
5. missing required top-level entries
6. missing required submodule entries
7. native differential pass %
8. wasm parity pass %
9. memory regressions (count + top offenders)

Any PR that worsens the scoreboard must include explicit exception sign-off and rollback plan.

## Update Workflow (Python Release Advance or Major Sweep)
1. Pin the new CPython tag and commit in `config/cpython_regrtest_sources.toml`,
   then `python3 tools/gen_stdlib_module_union.py --refresh-sources`
2. `python3 tools/gen_stdlib_module_union.py --write`
3. `uv run --no-project python -B tools/venv_exec.py python tools/gen_stdlib_members.py --write`
4. `python3 tools/check_stdlib_intrinsics.py --update-doc`
5. `python3 tools/check_stdlib_intrinsics.py --critical-allowlist`
6. sync rollup docs:
   - `docs/spec/STATUS.md`
   - `ROADMAP.md`
   - `docs/OPERATIONS.md`
