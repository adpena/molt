# Verified namespace premises

Status: tooling source closures, user-program discovery and frontend premise transport
are implemented (2026-10-30). Target qualification remains a separate obligation.
HF-226 owns the namespace contract. The [compiler pipeline](rust_compiler_pipeline.md#order)
owns the migration of these facts through discovery to call binding (HF-900,
HF-938, HF-981 and HF-908). The results below describe the revisions measured.

## Discovery contract

For a pinned target, entry, provider order and declared roots, discovery gives the
import resolver the modules to load, gives lowering the callable bodies and
initializers that can execute, and gives binding analysis the writers that can
invalidate each fact. A selected import preserves module initialization, failure
and publication order. Selecting a function value preserves its creation effects.
An invocation needs an executable body even when it arrives through a descriptor,
a decorator, a callback or a runtime entry.

A module is dead only if no reachable operation needs its initialization, exports
or identity. A body is dead only if no reachable invocation or observable escape
can use it. Both claims require a settled graph that includes the effects of every
possible writer. An unknown key ranges over every member of its possible owners.
A changed provider, binding, receiver or writer invalidates dependent answers.
Cycles still awaiting an answer cannot establish absence.

The following changes distill these rules. Each row names the previous assumption
or repeated work it displaces. The explicit-root test and Python lowering policy
are unchanged.

| Change | Rule and work removed |
| --- | --- |
| Finite names | Carry the proved set to each reader. Drop the widening of every multi-name read to all members. |
| Binding plans | Reuse the same scope bindings and carry settled demand through provider waves. Stop rebuilding identical binding plans for each visit. |
| Imported values | Join stored fields with reached readers, including mapping aliases. Drop the assumption that an imported module exposes all fields on every use. |
| Namespace effects | Separate storing into a mapping from observing its contents. Drop publication of operands for calls proved inert. |
| Class and decorator activation | Follow the actual operand and invocation. Drop activation of wrapped bodies solely because a wrapper was created. |
| Frame writers | Reopen the facts a reachable writer can change. Drop unconditional closure of class locals across callbacks on older targets. |
| Intrinsic reads | Declare the member read by a class consumer in the identity catalog. Drop an opaque escape of every class value for a proved read. |
| Source metaclasses | Check the forwarding path and namespace effects. Drop the assumption that all class creation runs arbitrary code. Recursive proof requests stay open. |
| Projected calls | Follow arguments to reached callbacks and writes. Drop the inference that reading a code object's type replaces code. |
| Reachability table | Check required and excluded edges separately. Replace the single mismatch count so excess work cannot hide a missing invocation. |
| Performance lock | Separate results taken with different namespace semantics. No discovery rule changes. |

The runtime descriptor rule already on main demands reduction providers such as
`copyreg` at reachable operations. Registering a method alone cannot justify a
module root. This rule belongs to the ABI producer.

### Reusing the standard library across applications

**Decision proposed for HF-908 and HF-981.** Solve a library fact once for
the assumptions it actually reads. Compile a body only on first executable
demand under a valid set of those answers. Each application still owns its
import order, initialized objects, callbacks, bindings and link roots.

**Target.** The earlier ARM native build of `import importlib` on experimental
tree `04cab6c868` took 181 s. These are whole phase measurements. They do
not tell us how much time within each phase is removable. Build a second,
different entry calling `importlib.import_module("json")` in a fresh client
of the same product store. The warm targets below are acceptance criteria,
not observations.

Measured on main `1daaabffa3` (2026-12-24, ARM guest under load, dev profile,
Cranelift, tools built, run `20261225T010750Z-e4f5f13f`): a tiny program
reaches 388 modules and 1,133 standard-library units. Cold it takes 123.6 s:
discovery 34.3, lowering 10.3, code generation 72.3, link 2.1. Unchanged it
takes 51.0 s: discovery 29.5, lowering 9.9, code generation 4.5, link 1.9.
After a one-line edit it takes 54.5 s, of which discovery and lowering are
42. Code generation already reuses 1,133 of 1,133 units. Discovery and
lowering have no early cutoff, so they are the cost of every edit.

| Phase | First build | Work on the second application |
| --- | ---: | --- |
| Backend preparation | 46.0 s including runtime rebuild | 0 runtime or compiler build seconds on matching products. Charge only identity checks, lease acquisition and process setup. |
| Discovery | 26.1 s | 0 repeat solves for unchanged library facts. Resolve the entry, new imports and invalidated dependencies. |
| Lowering | 8.1 s | 0 repeated body lowering for admitted library fragments. Lower the changed entry and misses. |
| Held compilation | 95.9 s | 0 code generation seconds for reusable library bodies, 0 bodies compiled without demand. Charge application code, newly reached or invalidated bodies and publication separately. |

Compare against a cold build of the second entry too. Estimate the remaining
phase totals from that entry's measured application work and admission cost.
Subtracting 141.9 s from 181 s would assume the whole of both phases disappears.

**Where to cut.** `SettledOutputs` currently indexes whole results by module
roots within an operation. Extract the stable provider and scope answers below
that key. Keep dependencies on positive and negative provider lookups, source
generations, target, policy, writers and callback effects. Rebind operation-local
IDs on admission. An application write or changed import answer reopens its
dependent facts and affected cycle to a fixed point, including withdrawals.
Unknown effects retain all possible demand. Run initializers in program order.
Never share initialized process state.

Carry settled symbolic declarations and references to `PreparedLinkSession`.
Use the existing native partition manifest and object store before opening a
body. Recheck linkage, ABI, layout, effects, toolchain and code placement.
A retained declaration still contributes runtime dependencies. Reuse the
runtime independently via `_ensure_stored_native_runtime` and its generation
lease. On a miss record which identity input changed before altering the key.
Build under the existing owner lock. Publish only complete generations and
release the prior generation after its last reader. Keep existing store bounds.

**Refusal and measurement.** Repeat with held-out `pathlib`. Compare fresh
and reused provider answers, exports, runtime requirements, stdout and exit
against fresh builds and CPython 3.15.2 where observable. Shadow and withdraw
an import, change a callback writer and change a runtime feature. Require the
affected misses and preserve unrelated hits. Report phase wall, peak tree RSS,
modules, solve counts, demanded bodies, Cranelift IR bodies, machine-code hits
and misses, and actual runtime builds separately. Require the reachability
table to retain every required edge. A faster run alone proves no reuse.

A design cost today is the operation-wide set of open demands. Losing the owner
of one value there expands unrelated receivers and can restart the whole solve.
Retaining owner and writer dependencies at that boundary now requires changing
the demand join and its invalidation tests. Persisting the coarse answer first
would also require changing the stored summary, invalidating cached objects and
migrating every reuse reader. Prove the narrower dependency before publishing a
reusable summary.

## Problem

By default the binding flow (`src/molt/compiler_analysis/python_binding_flow.py`) assumes that any callback
(a call, an import, an iteration or context-manager callback) may rebind every global and canonical
member of the module under analysis. It applies `EXECUTES_ARBITRARY_PYTHON`, expires every module slot
through the taint epoch and invalidates every member. Only a fixed list of canonical imports
(`_CANONICAL_IMPORT_IDENTITIES`) escapes. After the first callback the analysis forgets two static facts:

1. **`TYPE_CHECKING` is False.** Graph discovery then compiles type-only imports. A program with
   `from typing import TYPE_CHECKING`, `import os`, `if TYPE_CHECKING: import decimal` compiles `decimal`.
2. **The module's `__package__`, `__spec__` and `__name__`.** A later relative import projects to
   `unknown_package`, and closures with `unknown_relative_sources="local_inventory"` cover every local
   module. The M35 frontend lowering scope covered all 1,409 `src/molt` files, so any edit invalidated the
   persisted lowering cache.

This default is stricter than Molt's language contract and inconsistent with Molt's own consumers:

- The [dynamic-semantics policy](../spec/areas/compat/contracts/dynamic_execution_policy_contract.md)
  (spec 0216) admits scoped mutation and excludes unrestricted `exec`/`eval`, arbitrary runtime
  monkeypatching and unrestricted reflection.
- The frontend consumes the graph's source authority. Callable candidates use
  `CallableId(module, definition site)`; an actual call keeps the existing runtime
  code/context guard unless a complete body and execution-context proof permits folding.
- The import flow (`python_imports.py`) trusted foreign code at calls ("Ordinary foreign code has its own
  global mapping") but widened metadata at iteration and context callbacks.

## Prior art (primary sources, 2026-10-15)

| Tool | `TYPE_CHECKING` | Imports and importer globals |
|---|---|---|
| Nuitka | `typing` is a hard module; `TYPE_CHECKING` is a trusted constant bound to the import (`nuitka/HardImportRegistry.py`, `nodes/ImportNodes.py`) | Import nodes do not escape module variables; only unknown calls and `import *` do (`Variables.py`) |
| Meta Lifeguard (PEP 810 lazy-import safety) | evaluated False (`src/traits.rs`) | Per-module effect summaries flag imported-module assignment, `sys.modules` access, `builtins.__import__` overrides and `exec`; unproven modules are unsafe |
| Cinder strict modules | `typing` stub sets it False | Top-level code is simulated; writing another module's values is rejected (`StrictModuleModifyImportedValueException`) |
| mypy, pyright, Ruff, grimp, Gazelle | matched by spelling | no binding model |
| PyInstaller modulegraph, cx_Freeze, pydeps, Pants | includes type-only imports (PyInstaller #8860 open) | no binding model |

Every surveyed tool resolves relative imports from the module identity found at discovery time; mypy
rejects a file reachable under two names.

## The premise

Under spec 0216 a module's globals change outside its own statements only through:

- **its own deferred code**: `global` declarations and own-namespace item writes with literal keys.
  Initialization stores such as `globals().pop("_require_intrinsic", None)` affect the current
  binding state; they do not authorize later callbacks to replace that name. The statement
  reaches no mapping when the program proves it a row of the own-namespace effect table
  (HF-1189, below);
- **named writes from other modules**: an attribute store, `setattr`/`delattr`, `__setattr__`, or a
  `__dict__`/`vars()` item write on a module reference (an import binding, its attribute chain, or a
  `sys.modules` entry);
- **the import system**, which binds every imported submodule as an attribute of its package.

Anything else (a module object handed to a generic writer, frame `f_globals` writes, `exec`/`eval` on
foreign globals, `gc` walks) is unrestricted reflection or monkeypatching, outside the contract. A module
whose own code reflects its namespace dynamically (an escaping `globals()`, a computed key, `exec`/`eval`
on its own globals) keeps the whole-namespace model for itself.

A star import writes the importing module during initialization; it does not grant later callbacks
ownership of every global. [CPython restricts it to module scope](https://github.com/python/cpython/blob/3bb231a6a5dc02b95658877318bf61501a7209e9/Python/symtable.c#L2375-L2389)
and [publishes exported values sequentially into current locals](https://github.com/python/cpython/blob/3bb231a6a5dc02b95658877318bf61501a7209e9/Python/intrinsics.c#L34-L117).
Binding flow invalidates the current module slots directly, including undeclared global/builtin
fallback reads, independently of the callback domain. Import flow preserves unknown metadata and
partial-publication effects. A star-exported receiver can name or shadow a module or import-hook
object: actual attribute, namespace, item and method mutations retain conservative foreign-write
and hook effects. A plain imported-function call or read does not by itself publish those writes.

Star imports can initialize or shadow module-global lookups. They cannot
initialize function parameters, optimized locals, comprehension targets or
resolved closure cells. The syntax summary derives that lookup custody from
the canonical lexical declaration authority, including `global`, `nonlocal`,
exception and pattern captures. Definition headers and the first comprehension
iterable retain their enclosing scope. Class mappings keep conservative lookup
effects, including their ability to shadow a closure cell. This follows
CPython's [scope analysis](https://github.com/python/cpython/blob/v3.15.0/Python/symtable.c)
and [name code generation](https://github.com/python/cpython/blob/v3.15.0/Python/codegen.c).
The projection visits each lexical scope once and uses enter/restore events
instead of copying enclosing name environments. Only sources containing a star
import require it. This is lookup provenance, not a proof that a receiver is
not a module; explicit import references retain their conservative named-write
classification. Native hook mutations, including augmented assignment, retain
conservative effects through parameters and closure cells: a lexical binding
can still carry an actual hook container. Summary versioning invalidates
records from the former lookup rule.

An unbounded callback premise also cannot prove that a fresh class mapping
stays private. An importer receives the active locals and can install a value
whose release during a later class store changes module metadata. A class-local
import alias still binds the class namespace; its callback and release effects
are a separate fact. Closed-inventory tests must supply the premise established
by their actual sources. Unknown imports and custom preparation mappings retain
the existing conservative effects, including own writers and exposed globals.

Canonical members follow the same rule: a callback changes `typing.TYPE_CHECKING`, `sys.modules`,
`sys.meta_path` and the other `PythonMember` facts only if some code in the graph writes them by name,
or mutates an import-hook object (`sys.modules`, `sys.meta_path`, `sys.path_hooks`,
`sys.path_importer_cache`).

Import-cache entry mutation and replacement of the cache object are distinct facts.
[CPython consults the cache by module name](https://docs.python.org/3/reference/import.html#the-module-cache).
An entry write can redirect a canonical acquisition only when its key may name one of the providers
in the generated identity catalog. Literal keys retain their actual names; formatted keys can prove
disjointness through fixed prefix, suffix and minimum-length bounds. Other computed keys remain
unknown. The write stays in the inventory even when disjoint; this fact does not prove callback
freedom. Operand dispatch transports source origins through the existing protocol/release demands,
including formatting, hashing, comparisons and contained values. Replacing or escaping a hook object
retains the broader invalidation contract.

Native list/dict methods use the builtin-shape authority's direct receiver-write facts, including
slot methods. These follow CPython's [list implementation](https://github.com/python/cpython/blob/3bb231a6a5dc02b95658877318bf61501a7209e9/Objects/listobject.c)
and [dictionary implementation](https://github.com/python/cpython/blob/3bb231a6a5dc02b95658877318bf61501a7209e9/Objects/dictobject.c).
A method that does not directly mutate its receiver can still invoke callbacks. A reached custom
replacement invalidates the native-hook premise independently; a method name alone proves no custom
receiver behavior.

## Design

1. **One summary authority.** The Rust compiler process computes the raw summary
   (`runtime/molt-discovery/src/namespace_summary.rs`, HF-938 Q1): one traversal of the canonical
   tree collects candidate sites and adds lexical lookup projection only for sources with star
   imports. It summarizes the own names its deferred code rebinds
   (`None` on dynamic own reflection) and its named writes to other modules' namespaces, as
   `(receiver spelling, name, construct, line, execution owner, source site)`.
   It is conservative by spelling; definition/source identities remain typed.
   The summary arrives with the source's syntax facts (`molt.cli.syntax_facts`), one record per
   target minor, text, relative-import package and native support selection.
   `compiler_analysis/python_namespace_writes.py` keeps the domain types, their persisted codec
   and the binding-dependent refinement. Binding-core policies, graph premises, activated bodies
   and arguments do not change syntax. A scan seeds its AST admission with the record, so graph
   and binding queries share that source generation's summary; intrinsic classification
   consumes the full scan's summary directly. Frontend lowering receives the own names on the
   source catalog (`PythonOwnNamespaceWrites`).

   The same syntax wave publishes candidate leading imports, synchronous
   undecorated definitions and calls through those import bindings from the
   complete canonical source. Source declarations alone grant no call
   specialization. The graph must still qualify namespace stability, import
   identity and the actual-to-formal transfer. Retained graph replay reads
   the same candidates and compares their relocated source identities.

   Unresolved module escapes through positional call operands retain the source call and
   operand position. Graph refinement drops the row only when every use of the value,
   through local aliases included, borrows the module under the current call proof.
   The invocation transfer owns this fact and intersects it across reaching alternatives.
   A missing or changed callee keeps the escape, including a local function shadowing
   a builtin. The one-argument identity, callability and type queries borrow their
   operand. Literal attribute selection keeps its receiver effects and may return
   its default, so the default can escape. Identity comparisons cannot publish
   the operands. Rich comparison and membership may hand them to Python.
   A returned namespace entry or default has independent provenance. General
   attribute lookup may invoke a receiver hook, so reading `__dict__` through
   that path provides no unconditional borrow.
   Go's [escape analysis](https://go.dev/src/cmd/compile/internal/escape/escape.go)
   likewise carries per-operand effects and independent result flows.
   The same graph refinement reads computed store keys from the evaluated name operand.
   A constant becomes a named store, a spelling bound restricts identity writes, and an
   unknown name stays conservative. Refinement publishes only the earliest surviving
   escape per owner and module target.
   Canonical private-name resolution precedes publication, so a class's
   `target.__member` and `global __name` retain CPython's mangled bindings while
   literal strings passed to `setattr` retain their exact spelling. Summary schema
   6 also retains each write's source site for deterministic same-line ordering.
   This uses the admitted AST's
   existing lifetime, adds no global or persistent cache, and adds no runtime work
   to compiled programs. Already resolved binding and host-source trees query
   the same internal projection without repeating private-name normalization or
   acquiring an otherwise unused AST digest. A cold normalized query costs one syntax traversal; a repeated
   admitted query costs one context lookup, with no hash, I/O or process launch.
   This follows LLVM's [analysis ownership and invalidation guidance](https://llvm.org/docs/NewPassManager.html#using-analyses):
   repeatedly computing an outer-unit analysis from inner-unit requests can make
   compile time quadratic. Molt's source generation is the owner here; a new or
   mutable AST cannot reuse an old generation's facts.
   A successful parsed source is identified by its resolved source path, exact
   text and target version. Diagnostic filenames are absent from the AST, so
   discovery's physical path and analysis's logical path share that read-only
   admission. Parse refusals retain their requested diagnostic filename;
   mutating lowering still parses its own tree, and an unretained miss adds no
   retained generation.
   **Read-side facts (static module cells, call_anatomy.md 4.5a).** The same traversal records
   every use of a namespace mapping by identity, read or write, as a `reflection` row (schema 11):
   `M.__dict__`, `vars(M)`, `getattr(M, "__dict__")` and a `sys.modules` entry's `__dict__` name
   their module; a function's `__globals__` or a frame's `f_globals` (also through `getattr` with
   that literal name) name none, so they reach every module. A use that reads only literal dunder
   keys (a subscript load, `get`, `__contains__` or `in`, an identity test, or a
   function-local alias used only so) is not a reflection: every module dictionary keeps its
   dunders. `own_namespace_line` is the first line whose code reaches the module's own mapping
   (`globals()`, a module-scope `vars()`/`locals()`, `exec`/`eval`) by any use. Reflection rows
   travel with the foreign writes, so only activated owners count; the graph aggregates them into
   `PythonNamespacePremise.namespace_reflected` and writes no member through them. A module that is
   reflected, or reaches its own mapping, keeps its dictionary namespace.
   An `importlib.import_module(...)` result is a module receiver like a `sys.modules` entry: a
   positional literal names it, any other name (keyword, starred, relative) reaches any module.
   **Private module execution (HF-956).** The proof of one namespace
   per body fails when a caller can select a body for private execution.
   The namespace capability catalog uses the runtime loader protocol and
   the qualified callable rows for module and path execution. An activated
   owner contributes a reflection row for an unknown module, since its
   argument can select any admitted body. Even discarding the result
   cannot make a second execution safe over process-wide storage. This
   read grants no write to the public namespace and adds no import root.

   **Dormant reflection (HF-900, 2026-12-01).** A reflection row joins only when its owner
   activates, and an escaped module value activates every definition in it. On the SQLGlot
   pipeline (181 modules) every module was reflected through one chain: `typing_extensions`
   cached `Match`/`Pattern` with `globals()[name] = value`, so its written names were unknown,
   every global read there escaped the whole module, and that escape activated the computed
   `sys.modules[...].__dict__` reads in `get_annotations` and `evaluate_forward_ref`, which no
   code called. Dropping only those two rows took the graph from 181 to 0 reflected modules, and
   so did respelling the cache with `global` declarations; neither is landed, because the
   respelling changes what a `str` subclass key observes (a raising `__hash__` no longer raises).
   A guard such as `name in ("A", "B")` or `name == "A"` does not bound a computed key: a `str`
   subclass whose `__eq__` answers true passes it, and `typing_extensions.__getattr__` then
   stores `getattr(re, key)` under that key (`Liar("compile")` writes the global `compile`). Only
   an exact `str` drawn from the literals bounds it (`type(key) is str` with the membership, or a
   loop over a literal tuple); the CPython 3.12.16 Lib census (686 non-test files) has no such
   guarded store: `globals()[<computed>] = ...` occurs in `importlib/abc.py` and `ast.py` (both
   PEP 562 caches keyed by a parameter) and `hashlib.py` (a module-scope loop the summary already
   names), and `globals().update(...)` in 7 files. The transfer now separates an unknown key in the source's own
   namespace from a computed foreign write. An own store publishes its right-hand side.
   A subsequent invalidated read can see either the original binding or a published
   value. Only a possible foreign writer of an unbounded key or code rebinding
   requires opening the module on that read. Keep the stored object's demands,
   including finalization, even when it has no static name.

   **A reflection is a read.** A reached dictionary read still requires publication
   of the module's names. The build uses this fact for static-cell selection,
   import observability and callable retention. The Rust callback and builtin
   analyses consume the actual writers. A store through an alias, a retained bound
   mutator, a computed key and a writable frame require separate evidence.
   The builtin identity catalog supplies the receiver effect and key scope for
   each exact native mapping method. A rebinding of the descriptor or a non-exact
   receiver removes the native premise. The source demand solver follows actual
   operands through formals to the receiving store. Unknown receivers stay open.
   The frontend wire omits the read flag from the writer inputs as of version 32.

   **When a builtin can change.** A store during initialization can occur
   between two calls of an already defined function. A whole-module identity
   proof must include those stores even though they are absent from deferred
   callback writes. On Linux AArch64, replacing `len` first through a subscript
   of `globals()` and then through its `update` produced `2, 2, 2` on both
   native backends at `f39335911e`. CPython 3.15.2 produced `2, 93, 51`.
   Trunk at `a01a7c8fd2` emitted an unconditional length operation with the
   same wrong result even though its lowering passes did not consume the
   builtin table. Its binding analysis queued a body before the item store
   had allocated a slot. Joining histories only for slots known at definition
   time omitted the new binding. Refreshing the activation inputs on slot
   growth at `55c419cc35` restored a live global load and call. Both native
   backends matched the oracle. The Rust path independently matched at
   `b0cfb5bd00`. Its summary projects immediate
   stores onto the builtin identity mask, with separate cases for a computed
   key and replacement of the builtins mapping. A lexical assignment of the
   same name in the witness would mask the defect. The differential isolates
   both forms on separate names.

   A mapping argument can reach Python even through an exact builtin.
   In particular, instance checks can dispatch to user code. A class may
   also shadow a builtin in a mapping outside the enclosing function's fast
   locals. Neither case licenses borrowing the argument as an observer.
   A computed store in the initializing module can replace the builtins
   captured by subsequent declarations. Use the same source revision for
   the builtin veto and statement import decision. A computed attribute
   lookup can produce a writable frame mapping. If that result reaches a
   writer, a later parameter read must see the live home on 3.13 and later.
   Follow the builtin identity through imports. An escaped getter can also
   supply the proxy to an unknown caller. The two routes forwarded the
   stale argument on both native backends at `41530a051f`. At `ab400e14e4`
   the saved, qualified and direct getters all observed the write on both
   native backends against CPython 3.15.2.

   **Open gap: escaped module dictionaries.** A `module_escape` row feeds escape writers only. A
   static-cell module whose value escapes can still have its mapping read through any receiver
   (`def f(m): return m.__dict__[k]`, then `f(mod)`), and the read misses the cells. Joining
   escapes with every non-module `__dict__` read would reflect every module on real programs
   (SQLGlot escapes a computed module, so its escaped set is every module). The precise cut asks
   the closed-world transfer whether a `__dict__` receiver may hold a module value.
   The settled import-graph record names the Rust syntax-facts producer beside the Python
   frontend, because its premises come from that producer's summaries.
   A function's `__builtins__` can expose the canonical builtins mapping, including through
   generated initializer metadata. Mapping uses publish a separate write effect when a key
   may change. A named local write carries its key, and an opaque consumer carries an unknown
   key. Local aliases and known formal arguments link to the slots that can write through
   them. The solver follows the reverse of those links when a slot becomes writable.
   The runtime import loader demand consumes writes that can reach `__import__`.
   **Code rebinding (2026-11-14).** `types.FunctionType(code, globals)` runs existing code over
   another globals mapping, so a function's global reads are its module's only while no code can
   obtain a code object. The traversal records a `code` row (module and name always `None`) for a
   read of `__code__`, `f_code`, `gi_code`, `cr_code` or `ag_code` (also through `getattr` with that
   literal name), unless every use cannot hand the object on: a `co_*` read other than `co_consts`,
   `__class__`, an identity or truth test, a discarded value, a return from an accessor named for a
   code attribute (its caller's read is classified at the caller), or a function-local alias read
   only so. The graph aggregates activated rows into `PythonNamespacePremise.code_rebinding`, which
   a native extension also sets (its C code reads code objects the scan cannot see). Its consumers:
   a module keeps its dictionary (static cells) and a function's imported-module global is not
   bound statically (module-attribute binding, F3). Third, frontend lowering
   (`python_namespace_binding_policy(..., lowering=True)`) sees the exposed definitions
   (`opaque_activation_sources`) only when the fact holds, so a method's builtin and global reads
   keep their proofs (`bench_class_hierarchy` -6.1% instructions). Graph discovery keeps the exposed
   set: with precise origins, its worklist turned the runtime closure's escape of the `types` module
   into an activation of `types.coroutine` and 17 more modules, a `sys.modules` writer among them,
   which cost `bench_math_numeric` its cells (+1,755%). A whole-module escape that exposes only the
   members read from it would let discovery narrow too. The pinned stdlib holds no activated `code` row; `asyncio`, `logging` and `unittest.mock` read
   code objects only for metadata. Oracle: `tests/differential/basic/function_type_foreign_globals.py`
   (static cells had read the defining module's cells under foreign globals).
2. **The binding flow takes a premise.** `PythonBindingFlowPolicy.foreign_namespace_writes` lists the
   names other graph code writes into this module (`None`, the default, means any name);
   `callback_member_writes` lists the canonical members code in the graph writes (default: all). With a
   premise, the taint domain holds only the module's own callback-writable names plus the foreign
   names, so a callback leaves every other global, the module metadata and unwritten members intact.
   `python_canonical_member_writes` maps a summarized write to members through the same
   `_member_write_mask` the flow uses for its own direct stores.
   The compiler-only `python_identity_catalog.toml` generates closed `PythonIdentity` and
   `PythonMember` types, stable raw-mask assignments, canonical acquisition tables and member-write
   guards in `python_identity_catalog_generated.py`. Builtin shape names project from those same
   declarations. `python_value_identity.py` owns queries on those masks, while binding flow owns
   source-ordered transfer; neither maintains a second acquisition or guard registry. The runtime's
   builtin-specialization guard bits remain their separate `runtime/builtin_binding_guards.toml`
   contract. Catalog generation adds no work to emitted binaries.
   Class mappings and exposed frame locals retain their own conservative storage taint. That taint
   does not imply a writer to every module-global name. Dynamic mapping stores preserve actual
   callable source origins at their existing escape boundary even when storage identity becomes
   unknown; source-owned metaclass and mapping alternatives use the same value worklist.
   Persistent binding storage separates a slot's raw namespace epoch from the current
   callback epoch. Two identical slot payloads whose raw epoch is already `-1` stay
   dirty for every later callback epoch, so a two-way join may retain that raw storage
   without joining its value payload again. An explicitly dirty stored slot must also
   have no owner to retain. This storage reuse preserves both predecessor histories,
   their writes and deletion witnesses; late growth of the callback domain still
   removes value and owner proof through the ordinary resolution rule.
   A supplied graph premise also seeds `entry_invalid_members`: a reached foreign writer may have
   run before this module's first canonical acquisition. Future callback writes and initial member
   uncertainty are separate policy facts. Standalone analysis retains its explicit initial premise;
   an unknown graph owner cannot supply a pristine-entry proof. Policy identity includes both facts.
   `python_namespace_binding_policy` in the existing graph authority applies
   foreign names, callback members and entry members together. User-program
   scans, compiler-host tooling closures and their closed-graph fixtures use
   this projection; target, module, deferred-body and discovery settings remain
   with their caller. Without a graph premise it returns the caller's policy.
   Tooling graph cache schema 21 rejects earlier request records, which could
   omit an import when another module changed `typing.TYPE_CHECKING` before
   the reader's first acquisition. An isolated CPython execution and the real
   eager closure distinguish that failure; a poisoned schema-20 record exercises
   persistent rejection without a remembered correct row masking it. The binding
   core already keys its entry mask, so its schema and the already-correct
   user-program scan records do not change. Applying a graph premise adds one
   immutable policy copy, with constant field count and no I/O, locking or
   process launch. A bounded macOS/CPython 3.12 control measured about 1.17 us
   added per closed-policy construction; it establishes no build-time gain.
   These are compiler/development costs, with no emitted-program work.
   The proof plan's `python-source-dependencies` rule selects the existing
   namespace, tooling-closure, source-request and scoped-key consumer families
   for their source authorities and tests. Targets join the existing local
   pytest cohort; toolchain admission and memory envelopes remain owned by the
   current planner. No Cargo command or second test runner is introduced.
   This follows [rustc's explicit query-input and invalidation model](https://rustc-dev-guide.rust-lang.org/queries/incremental-compilation-in-detail.html):
   every fact that changes a query's result must participate in its authority.
   Tooling graph cache schema 23 records whether import analysis invoked its
   binding query. An analysis that never asked for binding facts shares one
   result across namespace rounds and sibling roots. The cache still binds the
   source bytes, module execution identity, import policy, manifest contract and
   analysis authority. An analysis that asked for bindings keeps its exact
   namespace premise key. Both paths validate the dynamic contract and resolve
   grouped requests against live topology. Namespace-write discovery continues
   to contribute each reached module's summary to the fixpoint.
   Further premise slicing must account for implicit module metadata, export
   protocols such as `__all__` and `__getattr__`, dynamic namespace reads and
   published source-value facts. Lexical name reads alone do not prove that
   those outputs are unchanged; current member masks remain intact.
3. **The import flow asks the binding flow.** `PythonBindingFacts.callback_metadata_writes` names the
   loader metadata fields that a callback can rebind. The import flow keeps the other fields and
   uses the source-point storage proof for each one. A stable `__package__` can identify a relative
   import even when `__spec__` may change. The runtime still owns observable loader checks and warnings.
4. **Tooling and program discovery.** For local tooling closures,
   `compiler_analysis/python_namespace_graph.py` owns
   `PythonNamespacePremise`, `PythonGraphNamespaceWrites` and `graph_python_namespace_writes`.
   It aggregates the existing summaries through the caller's module resolver; source capture, package
   children and graph discovery stay with the caller. `local_python_import_closure` walks the graph
   assuming no named foreign write, summarizes every reached module (cached in its analysis row), and
   walks again until the premise it assumed is the one it found. Writes only add names, so the premise
   grows monotonically. A package's premise always includes its child module names from the
   filesystem, so it never depends on which children the graph reaches.
   The Rust filesystem owner accumulates the user program's writers in
   `molt_discovery::namespace_graph::GraphWrites`. Its `ReachedWrites` records
   which source rows have run or escaped, along with writes found by following
   a namespace mapping through actual arguments. A mapping carries its owner
   and acquisition site. An indirect writer records where that value reached
   a mutation or an operation that could expose it. Both sites appear in the
   builtin refusal when this route supplies the witness. An unknown key can
   affect every builtin in that mapping. A syntax summary alone cannot
   establish a builtin identity across those calls.
   Module initialization joins immediate writes and
   reached deferred bodies join their own writes once, independently of argument contexts. Full
   inventories retain all owners. Headers and class bodies keep their enclosing execution owner;
   lazy annotations without a schedulable body remain conservative under that owner. An unused
   function's namespace escape cannot widen the entire graph before it is reached. A delta
   wakes only affected module projections and already reached deferred contexts; the existing
   source-value worklist retains their dependencies. Canonical-member or unknown-target deltas
   wake all affected sources. Reprojection reuses captured bytes and cached source facts, and
   identical context/premise pairs do no further scan. Uninspected native/artifact/catalog owners
   contribute unknown writes rather than an empty proof. The resulting scan authority carries
   its actual premise to runtime-import policy, frontend contexts, cache identities
   and workers. The premise carries foreign names, future canonical-member writes,
   entry member uncertainty, noncanonical providers, opaque source activations and
   code rebinding. An opaque caller widens argument values. Executing the same code
   over another globals mapping also requires an admitted code rebinder.
   Unknown opaque custody is distinct from a proved empty set. Source bodies whose
   real function/class values escape, are recreated or have visible attribute mutations
   retain conservative activation. Exact callees transfer arguments through the
   formal-parameter worklist. A call's argument transfer subscribes to actual and
   callee candidate growth, receiver binding, and callable declarations. Its
   result can grow independently. Each transfer projects an actual's provenance
   once per packing mode even if many candidate callees accept it. The dependency
   split follows the fixed-point work savings of
   [differential dataflow](https://www.cidrdb.org/cidr2013/Papers/CIDR13_Paper111.pdf).
   Frame entry similarly publishes captures, parameters, and empty local slots as
   one abstract state before executing user statements. A body is scanned once
   per argument class, not once per
   argument: a positional parameter that the body observes only through
   string-literal tests, branches those tests narrow, and the message of a raise
   that reaches no source callee shares one scan for every argument outside its
   literals. A source-owned plan captures its syntax once. The generic module
   scan checks typed call evidence and publishes a `PythonActivationPartition`
   independently of body outcomes. The solver retains each original argument
   tuple and combines observed partitions conservatively. Activated scans publish
   return and yield facts for their own body. An argument-specialized scan cannot
   revise the generic partition. Inventory and runtime catalogs retain complete
   outcomes. Literal `getattr`/`hasattr`/`delattr` select real member
   sources; unknown selectors retain protocol and escape effects. Class allocation,
   method folding and unguarded field access additionally require unexposed
   definition/method identities (`class_namespace_closed`). Exposure is not a layout
   fact: an exposed class keeps its inferred field offsets, because a mutation of the
   class or of any base advances its layout version (as CPython's `PyType_Modified`
   does) and the per-site field cache keys on the global type version; an exposed
   base still makes its subclasses dynamic (HF-812).
   A declined constructor proof calls the actual class protocol.

   Inventory scans collect deferred writes without asserting they ran before another
   module's first acquisition. Activating an execution owner contributes its entry
   writes and wakes dependent projections. The source-demand fixpoint also wakes
   changed opaque-source premises. Import scan schema 40 rejects older owner/value
   records. Target platform and version scalars, cache entry provenance and provider
   exclusions participate in the same scan authority; none is inferred from a host
   spelling or supplied by a second frontend registry.

   Package search paths belong to the same source-scan authority. A regular package
   starts at its original `__init__.py` directory; a generated namespace package
   retains all real namespace portions in search order, and a native support slice
   retains its original package directory. A generated filename cannot supply this
   identity. Ordinary authority joins reject a changed root sequence. The child inventory is cached by that canonical root
   tuple, independently of generated byte generations. Immutable authority updates
   reuse the canonical tuple without resolving the roots again. Generated namespace
   and importer sources join the same operation-wide discovery before publication,
   capturing their actual byte SHA and converged writer premise.

   This follows [PEP 420](https://peps.python.org/pep-0420/)'s namespace portions and
   [CPython's path finder](https://github.com/python/cpython/blob/v3.15.0/Lib/importlib/_bootstrap_external.py).
   CPython's namespace `__path__` can change with its parent path; Molt captures the
   admitted roots for one build operation. A root change requires fresh admission,
   never reuse of an older precise premise. This host-side topology work adds no
   analysis to emitted binaries.
   The same operation now retains raw-source leases and semantic filesystem
   observations through frontend cache/worker transport and artifact publication.
   Entry selectors, root discovery and graph lookups share the topology owner;
   byte changes, new shadows or changed package portions require fresh admission.
   The [source custody contract](../internals/source_scan_authority.md) defines
   the cache generations, worker receipts and prepublication fences. This is a
   prerequisite for precise frontend premises, not evidence of their adoption.
5. **Dead relative imports are lexical edges.** When the import flow proves a relative import never
   runs (a statically false `TYPE_CHECKING` branch), the full lexical graph resolves it from the
   module's identity, as it keeps a dead absolute import. Before this, such a statement failed the
   executable-tool closure with an unknown anchor (also on main).

## Results

Lowering scope on the real tree (isolated `MOLT_CACHE`, Apple M-series):

| | main aedec0934 | this design |
|---|---|---|
| files in scope | 1,409 (whole-tree coverage) | 242 (import graph only) |
| fixpoint rounds | n/a | 1 |
| cold | 4.09 s | 4.02-4.14 s |
| warm | 0.14 s | 0.04-0.05 s |

An edit outside the 242 files no longer invalidates the persisted lowering cache.

## Operation-wide discovery

`_ModuleGraphDiscovery` owns one namespace index, source-value worklist and source
job queue from entry preparation through native/runtime/importer materialization.
Every production extension carries this explicit owner. A frozen graph snapshot
does not contain the execution provenance needed to resume discovery.

Source state moves from admission to projection, then back to projection only
when its mode, native selection, namespace premise or source context changes.
The drained queue is the convergence boundary; final publication verifies captured
bytes. Each source keeps its original resolution roots and admission context.
A full-depth runtime custody promotion adds that permission to the original
context rather than interpreting application imports under support-library roots.

Full source permission grants availability, not execution. Inventory projections
retain the runtime-import protocol and dynamic-anchor requirements of deferred
code. Execution projections admit imports, cache writes and source execution
requests only when their source owner is demanded. Runtime catalog custody covers
every body;
only that full-owner scan retires prior partial body jobs. Scoped foreign writes
likewise join the namespace premise when their owner activates. Native module
cache storage retains values without exposing their namespaces, including the
implicit current-module provenance of `sys.modules[__name__]`; key callbacks
remain a separate incidence even when a value is also held.
Stdlib intrinsic classification explicitly requests full import-site inventory:
another module's deferred import can read a private intrinsic binding even when
that binding's defining module never loads it itself. This availability proof
does not admit that deferred import as executed application code.
Lowering analysis also requests inventory to scope dependencies of available
function bodies. Its raw-source inventory cannot replace an execution scan:
purpose travels through the resolver and persisted request keys and payloads,
and precomputed projections carry a typed purpose checked before graph reuse.

Literal member selection passes typed parameter-source argument facts into the
canonical binding fixpoint. Its control flow proves branch selection and abrupt
completion, including a return before a lazy hook's tail. Parameter stores and
callbacks follow the same fact lifetime as all other bindings. There is no
consumer-side reconstruction of that activation's control flow.

The same activation-input authority accepts a joined `PythonStringAlternatives`
value. One frame receives its finite static key domain and the canonical join of
its exact-string expression facts; it does not create a body job for each name.
An empty set is not an unknown argument. Unknown actual coverage removes the
parameter fact, and ordinary stores, callbacks and opaque activation namespaces
retain their existing widening. The input contract does not establish complete
caller coverage: direct-call selection must prove that separately before supplying
a domain. In particular, a finite name cannot make a loader-aware module
constructor fresh or make an escaped `sys.modules` receiver exact.

One local producer closes caller coverage without a graph census: an admitted
function frame that only defines a plain local helper and directly calls it with
positional string literals. Every observed call must select that same exact
source function; any unknown actual, unpacking, keyword, alternate parent
statement, self-reference or escape refuses the projection. The existing opaque
activation and frame-writer premises must also be closed. The queued helper
frame joins all those literals once, so ordinary truth/completion analysis can
omit an impossible import branch. Earlier call-fact reads remain recorded
cross-job dependencies; they cannot become independently replayable leaves.

Versioned stdlib APIs gate their producers and imports, not just their public
aliases. The asyncio call-graph classes and helpers, including their dataclasses
dependency, are constructed only for Python 3.14+. Their `_EXPOSE_GRAPH` selector
uses the existing target-version intrinsic's proven minor field before another
acquisition can invalidate that binding. This lets ordinary unreachable-region
proof omit the source requirement on older targets; it does not grant permission
to discard a reached import merely because its bound name has no later load.

A named writer delta wakes only its prior target sources and reached body contexts.
Revisions of completed scans wait until pending admissions and first body demands
drain, then run against the latest premise in one wave. New opacity facts still
revise their full five-field authority immediately. This avoids repeatedly
walking every completed body while a wave discovers more exposed owners; the
drained revision queue remains part of the convergence boundary.
Active rows are also indexed by logical receiver name: a later namespace package
can acquire a generated source path without losing writes observed before that
path existed. A closure result separates its own module/reason membership from
revised prior authority rows. Publication validates and merges only those deltas,
without copying the enclosing graph prefix for every extension. Repeated requests
with identical projection inputs retain the same worklist and perform no scan.

Native helpers use a semantic view of their original captured source. The existing
pruner selects roots before import/value/default/kind analysis and frontend lowering;
there is no intermediate unparse/file/reparse or generation-transfer lane. Original
source spans keep every deferred owner identity stable as roots grow. Explicit raw
Python initialization dominates a helper selection, and scan depth never decreases.
Selected native views provide dependency inventory before graph ingestion.
The native artifact's actual callable exports separately seed canonical source
demands; retaining a transitive lowering binding does not execute it. Export
demands survive promotion to raw source. Resolver keys include inventory purpose
even when selecting every definition leaves the native and raw AST identical.
The resolver retains one current selected AST per source/target. Syntax/request and
runtime-policy caches distinguish raw SHA, target, depth and selection. Root planning
and views reuse the same original parse; telemetry counts actual parse/prune work.

This follows the explicit dependency identities and demand-driven reuse described in
[rustc's incremental query design](https://rustc-dev-guide.rust-lang.org/queries/incremental-compilation-in-detail.html)
and [MLIR's analysis preservation contract](https://mlir.llvm.org/docs/PassManagement/#analysis-management).
Molt uses the existing monotone value solver because admitted source views only grow
and keep original identities; a retracting incremental engine adds no benefit to
this operation. Changed source bytes fail custody and start a fresh operation.
All of this is compiler-side analysis; emitted programs perform none of it.

The admitted AST owns its source coordinates together with its other syntax
facts. The binding transfer and both import metadata projections read one
five-field source key. Binding facts hold stable keys across reparses without
retaining syntax through the published index. A deferred fork shares its
read-only admission. Nodes synthesized during transfer compute their
coordinates from their own positions.

Deferred jobs hold scope and history indices into the analyzer. Forks share
immutable job descriptors and sealed lexical histories while retaining their
own state, queue, and scope tables. A revisit replaces only the affected job
and an initializer checkpoint snapshots only its open lexical history.
In a Linux arm64 SQLGlot diagnostic over 1,200 binding projections, 3,031
forks carrying 946,440 job references took 3.35 s before and 0.48 s after in
process CPU time. The projected execution effects matched. This is partial
frontend evidence for HF-938.

Import metadata flow carries each disjunction as an immutable set of
alternatives through expressions and completion edges. Each join applies the
existing alternative limit before the flow continues. Unknown callback results
are reusable within one projection.
The solver publishes each distinct disjunction in stable order after it
finishes, with explicit empty entries for sites it proved unreachable.
This keeps the work to order published facts out of the fixed point.

Runtime-import support is a projection of that same reached execution walk.
The import visitor records ordinary import statements and possible canonical
import or `find_spec` calls after its reachability check, before static-target,
helper or runtime-catalog resolution. Intrinsic and future-import exclusions
retain their existing semantics. Synthetic support imports do not imply a
reached Python import operation. Initialization and deferred owner/argument scans
use their actual execution regions and namespace premise for requests. Full
inventory also records protocol requirements of available deferred regions,
without treating them as executed import requests.

This removes the former protocol prepass: one additional O(R) execution-region
walk, its evaluate-node tuple and a binding-core lookup for every computed scan
of R regions. Existing persisted hits already contain the bit and do not pay
this computation. There is no new memo, changed cache protocol or narrowed
premise. Sharing the existing operation-local analysis follows
[LLVM's analysis reuse and pass locality](https://llvm.org/docs/NewPassManager.html#using-analyses).
The bounded matched production-projection measurements and remaining graph
work are recorded under HF-285 in the findings ledger; they do not establish
whole-build or emitted-program performance.

## Premise consumers

The [filesystem revision](rust_compiler_pipeline.md#filesystem-and-namespace-publication)
checks package topology and provider observations before reusing a graph.
The per-module lowering context and the Rust body publisher consume the
settled premise. A source edit can therefore invalidate an unchanged caller
by changing the set of writers.

Source scan authority retains the raw SHA from its existing byte snapshot;
precomputed scans reference that same field. Ordinary joins reject conflicting
generations. A source-byte change requires a fresh build operation; native
helper selection never creates a replacement source generation. Runtime-import policy fences every identified
source, including foreign writers, before and after its cached or fresh query.
Neither a matching path nor unchanged size/mtime proves unchanged bytes.
Unknown/uninspected records grant no captured-generation proof.

This follows the dependency identity principle in
[rustc incremental compilation](https://rustc-dev-guide.rust-lang.org/queries/incremental-compilation-in-detail.html)
and [LLVM content addressing](https://llvm.org/docs/ContentAddressableStorage.html).
It reuses the current snapshot and file-hash owners rather than adding another
source store or AST pass. The frontend now carries the same raw-source lease
through cache/worker transport and prepublication fences; a runtime-policy fence alone does
not qualify that boundary. Guarded function dispatch candidates remain distinct
from immutable binding facts.

Standalone source scans without a closed graph remain conservative; they cannot invent an empty
foreign-writer premise. Their type-checking and reentrant-import controls continue to test that
boundary. User discovery now supplies the actual graph premise instead of changing that default.

## Frontend premise adoption: exact builtin certificates (HF-226, HF-79)

Status: implemented on lane `lane/family-b-premises` (base origin/main
f1d450c4f1529fd00d11780c748a2af8ca403dfa), 2026-11-05; acceptance results
are under "Results of this lane". This section closes the builtin part of HF-226's
frontend premise adoption and of HF-79's proven bindings. Source callable,
class and import certificates remain open (see "Scope cut").

### Problem (baseline, main f1d450c4f1)

The frontend already analyzes each module under the graph's actual premise
(`statement_scope.py` passes `namespace_premise` to `analyze_python_bindings`).
Under that closed premise the flow proves `str` and `range` exact in a function
body: for the canonical `isinstance` primitive the read facts are
`identities == BUILTIN_STR` and `BUILTIN_RANGE`, not invalidated. The frontend
ignored that proof. It treated every builtin read in a function as a live
lookup (`expressions.py` sent `BUILTIN_TYPE_TAGS` names to `MODULE_GET_GLOBAL`)
and opened a runtime guard for every read with a guard bit
(`_project_builtin_guard_bits` gave a bit to every read the module never binds).

The baseline release IR of the canonical `isinstance` primitive
(`molt build --build-profile release --emit-ir`, macOS arm64, 29 admitted
modules, binary 35,707,440 bytes with symbols kept) shows, per loop iteration:

- `molt_guard_builtin_bindings(isinstance)`, a runtime call, opens a fast and a
  slow arm around `isinstance(objs[i & 63], str)`;
- `module_get_global('str')` runs in both arms: the subscript ends the guard's
  coverage walk, so the fast arm does not cover `str`. It misses the module
  dictionary and then hits the builtins dictionary.

The `for i in range(n)` guard also duplicates every loop body into a fast arm
(counted loop) and a slow arm (iterator loop), in all four measured primitives.
`isinstance` and `issubclass` had no catalog identity, so the flow read them as
`OTHER | UNBOUND` and could never prove them.

The baseline has two related defects, found by mechanism:

- The guard's fast arm trusts the binding as a proof of call shape:
  `def f(): return len()` crashes the frontend (`IndexError` in
  `_emit_proven_shape_builtin_call`).
- Named builtin lowerings replace the live read without a proof. A guard's slow
  arm still emits the `ISINSTANCE` operation, so a `builtins.isinstance` or
  `__builtins__` writer cannot replace it, as CPython allows.

### Prior art

- CPython 3.12 specializes `LOAD_GLOBAL` into `LOAD_GLOBAL_BUILTIN` behind dict
  keys-version guards on the globals and builtins dictionaries
  ([`Python/specialize.c`](https://github.com/python/cpython/blob/v3.12.0/Python/specialize.c),
  `specialize_load_global`; PEP 659). Molt's existing HF-F177 guard is that design.
- Ahead-of-time compilers that close the program drop the guard. mypyc treats
  builtins as fixed and documents monkeypatching them as unsupported
  ([mypyc differences from Python](https://mypyc.readthedocs.io/en/latest/differences_from_python.html)).
  Nuitka lowers an unshadowed builtin name to a builtin reference node
  (`nuitka/nodes/BuiltinRefNodes.py`). GraalVM Native Image folds values its
  closed-world points-to analysis proves constant
  ([Native Image basics](https://www.graalvm.org/latest/reference-manual/native-image/basics/)).
- Molt's spec 0216 closes the program, and this document's premise bounds every
  writer. The flow's exact identity is therefore a proof, not a speculation,
  and needs no guard. Unproved reads keep CPython's guard model.

### Reconciliation with the retired HF-79 bundle (e407112cc01b0bf5ea1a9f5d5f73a9dc60f57446)

| Bundle element | Decision | Reason |
|---|---|---|
| `PythonExpressionFact.exact_builtin_name`, `BUILTIN_NAMES_BY_IDENTITY` projection | Reuse, rewritten | Same typed query; the projection moves into the generator with the other identity tables, and the query requires a global lookup. |
| `_builtin_binding_name`/`_builtin_binding_proven` replacing `_builtin_guard_covers` | Reuse, rewritten | One authority for "this read selects the builtin": the flow's proof or the guard's fast arm. |
| Exact reads get no guard bit | Reuse | A proved read needs no guard. |
| Proved value read lowers to `BUILTIN_TYPE`/`BUILTIN_FUNC` | Reuse, narrowed | Types only. `BUILTIN_FUNC` resolves the published name again (`molt_func_new_builtin_named`, `lookup_builtin_name`), so a function value gains nothing and keeps the live read. |
| `__builtins__` writer excludes proofs | Reuse, moved | The bundle checked it only in its callable projection. Here it sits in the builtin fallback of `_resolve_name` (`_builtins_mapping_rebindable`), the one place that produces builtin identity. |
| `builtin_specializations` call-shape mask | Reuse | A value proof does not prove invocation shape; see the `len()` defect above. The flow's `builtin_call_shape` is the shape authority. |
| `isinstance`/`issubclass` identities | Reuse, narrowed | Only these two are needed to remove the guard from the `isinstance` loop. The bundle added 29 builtins at once. A catalog identity turns an `OTHER` read into an exact one, which changes call effects, operand escape and source demand wherever the builtin appears, so every new identity needs its own census. |
| Exact `isinstance` call: protocol-only operands | Drop | Ordinary unknown-callee operand escape stays, so discovery does not change. Precision belongs to HF-181. |
| Source callable/class/import certificates, direct-call ABI, class slots, receiver custody (03ffde220d54dcc906d763cbfb06f0157a7ce54e, d8a34f545a4356d306e37b891bce4cfe88c8bcb3) | Drop from this lane | See "Scope cut". |
| Uncertain-read `escape` removal, `vars()` projection, dict literal-key selection, `source_value_receivers` | Drop | Discovery precision changes (HF-181), with their own failing census and dataclass discovery. This mechanism does not need them. |

### Mechanism (this lane)

1. **Catalog.** `python_identity_catalog.toml` gains the `BUILTIN_ISINSTANCE`
   and `BUILTIN_ISSUBCLASS` identities and their `BUILTINS_*` member guards. The
   generator projects `BUILTIN_NAMES_BY_IDENTITY` for every catalog builtin.
2. **Builtins mapping custody.** CPython takes a frame's builtins from
   `globals["__builtins__"]` when the function is created
   (`_PyEval_BuiltinsFromGlobals`); Molt's runtime does the same
   (`frames.rs`: `frame_effective_builtins_bits`,
   `frame_stack_active_builtins_bits`). `_resolve_name` adds `OTHER` to the
   builtin fallback when `_builtins_mapping_rebindable()`: this module binds
   `__builtins__` anywhere, or the premise lists it as a foreign write. The
   check is module-wide, so a read before the write is not proved either. Its
   soundness rests on the closed premise's foreign-writer list being complete,
   as every other premise fact does. An open premise is unchanged: its
   callbacks already invalidate reads.
3. **Guard bits.** `_project_builtin_guard_bits` gives no bit to a read whose
   fact is exact for the same name (its docstring states the rule).
4. **One frontend authority.** `_proven_builtin_name(node)` returns the builtin
   when the fact is exact (`exact_builtin_name`: not invalidated, global
   lookup, identity is exactly one catalog builtin) or when the enclosing
   guard's fast arm covers the read. `_builtin_read_replaces_guard(node)` is
   the subset with the fast arm's specialization policy: a covered read, or an
   exact read in a Python function activation, where the guard model applies.
   Only that subset lowers a shape call without retaining the live callable
   across argument evaluation; module code keeps the call fact's own elision
   proof (`callee_elision_safe`), as on main. The runtime guard admits only when the
   frame's builtins dictionary is the sealed builtins namespace
   (`binding_guards.rs`, `active_frame_admits`), so a fast arm also excludes a
   replaced `__builtins__` mapping. Every former `_builtin_guard_covers`
   consumer (shape calls, `_specializable_builtin_name`, `range` loops, the
   invalidation query, `super`) uses it.
5. **Call shape.** A proved shape call also requires the call fact's
   `builtin_specializations` bit, which the flow computes from
   `builtin_call_shape(...).specialization_valid` for each possible shape
   builtin. An invalid shape calls the builtin, which raises its own error.
6. **Named lowerings need the proof.** `_named_builtin_unproved` sends a
   catalogued, non-reflective builtin whose read is not proved to the live
   read and a dynamic call, before any named lowering. Names without a catalog
   identity keep today's lowering (see "Open siblings").
7. **Value lowering.** `_load_name_expression` calls
   `_emit_proven_builtin_value`, which emits `BUILTIN_TYPE(tag)` for a proved
   type: the runtime's canonical type object, which is the object `builtins`
   publishes. A proved function value keeps the live read.

Module-scope reads use the same facts: before any callback, and under a closed
premise after callbacks, an exact module-scope read lowers the same way. In a
loop that mixes proved and unproved reads, the proved reads lower to their
values in both arms of the guard that the unproved reads still open.

There is no new op, runtime entry, cache or registry. Every shipped backend (Cranelift and LLVM, which also emits WASM)
already lowers `BUILTIN_TYPE`, `BUILTIN_FUNC` (with the
manifest ABIs `molt_isinstance`, `molt_issubclass`), `ISINSTANCE` and the
counted loop; the frontend already emitted these operations before this change.

### Invariants

- An exact read implies, over the closed graph: no writer of the module slot
  (own, `global`, literal reflection or named foreign write), no write of the
  `builtins` member, no writer of `__builtins__`, and a stable activation
  namespace. A source body whose code reaches another `FunctionType`
  activation is in `opaque_activation_sources`, and its reads are `OTHER`.
  Any one writer keeps the guard.
- An open or unknown premise proves no read in a function after a callback;
  standalone compilation therefore keeps today's guards.
- A slow arm honors exact facts but never opens or trusts a guard.
- A named lowering of a catalogued builtin implies a proof at its callee read.
  This lane covered catalogued builtins only; the HF-776 section below
  extends the invariant to every builtin read.

### Costs

Compile time: one fact lookup per name read and one `builtin_call_shape` query
per call whose callee may be a shape builtin, both inside existing passes.
Emitted code: per proved type read, one `BUILTIN_TYPE` call replaces up to two
dictionary lookups, and a proved callee needs no guard call; a proved `range` loop is emitted once instead
of twice. No runtime state, allocation or synchronization is added. An
unproved catalogued call in a guard's slow arm becomes a dynamic call; it runs
only after its guard fails.

### Scope cut, with evidence

- **Source callable/class/import certificates.** Removing the lookup of a module
  function or class needs a value source other than the namespace: either a
  value-free direct-call entry (the bundle's 03ffde220d: native/LLVM/WASM call
  ABI, recursion admission, invocation publication) or a static module slot (a
  new IR op in every backend). The findings ledger's HF-79 row records that
  version at `dynamic_call` 0.9977x of base and primitive binaries 22.8 to
  30.9 MB, with a failed census. Today's guarded
  call (`call_guarded`) needs the callee object for invocation publication
  (`emit_invocation_publish`), so removing admission alone cannot drop the
  lookup. A typed pure read of a proved binding, which LICM and GVN may hoist,
  is the smallest next design. It is a separate decision.
- **Acceptance axes without binding work.** The per-iteration IR of `loop`
  (`inplace_add`, counted index) and `dynamic_call` (`call_func` of a local)
  contains no namespace operation on main. Premise adoption cannot change their
  per-op slope; their costs are the counted-loop and call protocols. The
  `dataclass_construction` loop has one `module_get_global('Point')` per
  iteration, which needs the class certificate above.

### Open siblings

Named lowerings of builtins without a catalog identity (`type`, `id`, `ord`,
`chr`, `print`, `object` and others in `call_dispatch_builtin_*.py`) still
replace the live read without a proof. A program that assigns `builtins.type`
or replaces `__builtins__` therefore still calls the canonical `type` where
CPython calls the replacement. Each needs a catalog identity, as this lane
gives `isinstance` and `issubclass`; that changes discovery for every program
and needs its own census. The lane reports this family to the integrator for
its own ledger row (HF-776; see "Every named builtin lowering requires a
proof" below).

Main also failed to persist the frontend lowering record of a module that
defines a dataclass: `local_classes` carries `dataclass_init_projection`, a
tuple of `DataclassInitField` dataclasses, and the lowering cache codec had no
case for it. HF-777 fixed this: `cache_keys._json_ir_default` writes a tagged
schema and `module_cache` restores it through `DataclassInitField.from_schema`,
which refuses a malformed payload.

### Acceptance and evidence rules

The primitive A/B (`tools/perf_scoreboard.py instructions measure` on base and
head, five runs per axis) passes when no Molt count rises beyond the instruction
signal's threshold (`tools/PERF_AUTHORITY.md`) and the `isinstance` per-op count
falls beyond it. The prototype
evidence before review was deterministic: the `isinstance` loop has no guard
and no lookup (182 to 82 IR ops in `run`), 29 admitted modules, and a binary of
35,161,472 bytes against 35,707,440. One unpaired instruction sample
(5,952 to 5,165 per operation) is anecdotal; the paired A/B is the claim.
The census passes when no program of the 144 admits a module that main does
not.

### Test plan

- Modify `tests/test_frontend_builtin_binding_guards.py`: under a closed
  premise an exact read has no guard bit, no `module_get_global` and one loop;
  a `global`, `__builtins__`, foreign or member writer keeps the live read;
  standalone compilation keeps both guards; `len()` in a function (proved and
  guarded) and at module scope calls the builtin; `globals` keeps its lowering;
  a guard's slow arm calls the live `isinstance`.
- `tests/test_gen_python_identity_catalog.py` and the generator check cover the
  catalog projection.
- Create, under `tests/differential/basic/`, run against CPython 3.12.16 on
  native, LLVM and WASM: `proven_builtin_values.py` (identity
  `is builtins.str`, metaclass `__instancecheck__`/`__subclasscheck__`, tuples,
  aliases, call-shape errors, zero-trip loops, comprehensions, module scope),
  `proven_builtin_builtins_mapping.py` (`__builtins__` replaced between two
  `def`s) and `proven_builtin_function_rebind.py` (`types.FunctionType` with
  custom builtins). The existing `builtin_binding_guards*.py` programs keep
  covering member, `global` and `globals()` writers.
- Census of the 144 programs, public stdlib dataclass discovery, the primitive
  A/B, and module counts and binary sizes for hello and the loop program.

### Review record

Raw reviews are in the lane's evidence directory
(`logs/agents/lane-family-b-premises/artifacts/reviews/`).

Round 1 (egm-design and egm-codebase-details, Sonnet, design file only): ten
and seven findings, no blockers. Fixed: status and tense, file markers and
paths, the `len()` regression test, `FunctionType` and module-scope coverage,
evidence and acceptance rules, code names, the slow-arm invariant, and scope
naming. The reviewers' `FunctionType` finding led to a differential; the
`__builtins__` mapping differential then exposed the named-lowering defect,
which item 6 repairs for catalogued builtins.

Round 2 (egm-implementation-readiness and egm-zoom-out, Sonnet, design file
only), covering items 2 and 6: eight findings each, no blockers. Fixed: full
hashes and a tracked citation for the bundle figures, guard coverage of a
replaced `__builtins__` mapping (the runtime guard requires the sealed
builtins namespace), the premise dependency of `__builtins__` custody, mixed
loops, the catalogued-only invariant, the user-visible consequence of the open
siblings, and results recorded below. Not adopted: removing helper names and
prior art (round 1 asked for exact code names; the prior art carries the
design decision).

Implementation changes after review, both narrowing: function values keep the
live read (`BUILTIN_FUNC` is itself a name lookup), and the fast arm's forced
callee elision applies only to activation reads. The existing module-scope
tests (`tests/test_frontend_builtin_shape_authority.py`) showed that module code
relies on the call fact's elision proof: a proved `str(source)` there would
otherwise lower to `STR_FROM_OBJ` typed exact `str`, although `__str__` may
return a subclass. The guard's fast arm has that typing on main; it is an open
sibling of this mechanism.

### Results of this lane

Measured 2026-11-05 on macOS arm64 against origin/main f1d450c4f1, release
builds with symbols kept, CPython 3.12.16 as oracle and denominator.

- **Primitive A/B** (`tools/perf_scoreboard.py primitives`, retired 2026-11-10 for
  `instructions measure`; five pairs per
  leg, base and head legs run separately; frontend lowering cache disabled in
  both legs because main fails to persist a dataclass record, see "Open
  siblings"). `isinstance` per operation: 5,976.4 to 5,187.8 Molt
  instructions (0.868x; ratio to CPython 7.516 to 6.524, noise bound 1.0%).
  Every other axis stays within its ratchet noise bound. `reduce_ex` per
  operation is bimodal in both legs (samples near 12.6 and 14.1 times
  CPython); its median moved with the sample mix (bound 26.1%). The `loop`,
  `dynamic_call` and `dataclass_construction` per-op slopes do not move
  (1.0084x, 0.9989x, 1.0001x), as "Scope cut" predicts.
- **Emitted code.** In the canonical `isinstance` primitive, `run` has one
  loop instead of a guarded pair and no `molt_module_get_global` or
  `molt_guard_builtin_bindings` call in it (machine code 3,932 to 1,613
  instructions). Binaries shrink: hello 35,640,008 to 35,110,584 bytes, loop
  35,724,712 to 35,161,432, `isinstance` 35,707,440 to 35,177,984,
  `dataclass_construction` 38,782,584 to 38,170,328.
- **Modules.** hello 29 to 29, loop 29 to 29, `isinstance` 29 to 29,
  `dataclass_construction` 32 to 32.
- **Differentials.** The three new programs and the five
  `builtin_binding_guards*.py` programs pass on native, LLVM and WASM against
  CPython 3.12.16 (24 cells). On main, `proven_builtin_values.py` fails to
  build (`len()`) and `proven_builtin_builtins_mapping.py` prints
  `after (True, 3)` where CPython prints `after ('custom', -1)`.
- **Discovery.** `test_public_stdlib_deferred_demand_graph` passes all eight
  programs, including the dataclass program.
- **Census.** Module-graph discovery of the 144 census programs (CLBG
  kernels, bench programs and a differential sample) admits the same modules
  on main and on this lane: 2,226 admissions each, no program gains or loses
  a module, no refusals.

## Every named builtin lowering requires a proof (HF-776)

Status: implemented on lane `lane/hf776-builtin-proofs` (base origin/main
6cbf288f590b10cac4e13b2d18027f9829d391c1), 2026-11-05. The problem section
holds measured base evidence; "Implementation changes after review" and
"Results of this lane" record what changed and what was measured. This section closes the
HF-226 open sibling "Named lowerings of builtins without a catalog identity".
The HF-226 sibling about fast-arm typing of `str(source)` at module scope stays
open, and so does `__build_class__` (see "Open siblings" below).

### Problem (base 6cbf288f59)

The frontend picks an operation from a builtin's spelling in three places, and
only one of them asks for a proof:

1. `_try_emit_named_builtin_call` (`call_dispatch_named_builtins.py`) checks
   `_named_builtin_unproved`, but that check covers catalogued names only.
   The scalar, iterator and fallback dispatchers then lower the uncatalogued
   names in the inventory below with no proof.
2. `_try_emit_named_call` (`call_dispatch_named.py`) lowers ten exception
   constructors (`EXCEPTION_NEW_*`), `abs` (`ABS`), `globals`, `locals`,
   `vars`, `dir`, `getattr`, `setattr`, `delattr`, `hasattr`, zero-argument
   `super()` (`molt_super_from_frame`), `classmethod`, `staticmethod`,
   `property` and `print` before it reaches item 1, so even the catalogued
   names among them have no proof check.
3. `_load_name_expression` (`expressions.py`) lowers a read of `NotImplemented`
   or `Ellipsis` to a constant, a read of any builtin exception to
   `EXCEPTION_CLASS` (the canonical class, by spelling), and `locals` and
   `__import__` to a `builtins` attribute read.

A read that the binding flow marks invalidated already takes the live path
(`visit_Call`). The defect is every other unproved read: a guard's slow arm,
and reads after a `builtins` member writer, a `__builtins__` writer or a
foreign writer that does not invalidate them. Measured on base (macOS arm64):
with `builtins.type` and `builtins.ord` replaced, the HF-226 repro prints
`replaced <class 'int'> 97`; CPython 3.12.16 prints `replaced replaced-type -1`.
This lane commits the repro as
`tests/differential/basic/named_builtin_replaced_repro.py`.

A probe on base measured the runtime side: dynamic calls of `globals`,
`locals`, `vars` and zero-argument `super` through a local alias give
CPython's results inside a method. The runtime callables read the caller's
frame. The probe covers one scope only, so the test plan adds a differential
that calls every frame-reading name through its live read in each scope kind.

### Inventory (search by mechanism)

The mechanism is "an operation or runtime callable chosen from `node.id`".
The search covered every comparison of `node.id`, `func_id` or `name` with a
builtin spelling or a builtin table (`BUILTIN_FUNC_SPECS`, `BUILTIN_TYPE_TAGS`,
`BUILTIN_EXCEPTION_NAMES`, `BUILTIN_SHAPE_NAMES`, `_name_resolves_to_builtin`)
under `src/molt/frontend`, and every caller of `_emit_builtin_function`,
`_emit_builtin_type_value`, `_emit_exception_class` and
`_emit_exception_new_from_args`.

| Family | Names without a catalog identity on base | Named lowering |
|---|---|---|
| Scalar calls | `type`, `object`, `id`, `ord`, `chr`, `repr`, `callable` | `TYPE_OF`, `OBJECT_NEW`, `ID`, `ORD`/`ORD_AT`, `CHR`, repr, `IS_CALLABLE` |
| Iterator calls | `slice`, `aiter`, `anext`, `any`, `all`, `sum`, `map`, `zip`, `min`, `max`, `iter` | `SLICE_NEW`, `ANEXT`, inline reductions, runtime callables |
| Named calls | `abs`, `dir`, `super`, `print` | `ABS`, `BUILTIN_FUNC`, `molt_super_from_frame` |
| Fallback calls | `ascii`, `bin`, `compile`, `divmod`, `enumerate`, `filter`, `format`, `hash`, `hex`, `next`, `oct`, `reversed`, `sorted` | `BUILTIN_FUNC` and `CALL_FUNC`/`CALL_BIND` |
| Constants | `NotImplemented`, `Ellipsis` | `CONST_NOT_IMPLEMENTED`, `CONST_ELLIPSIS` |
| Exceptions | the 69 builtins exception spellings present on every supported target | `EXCEPTION_CLASS`, `EXCEPTION_NEW_*` |

The partition of the two builtin tables on base:

| Table | Names | Already catalogued | No named lowering | New rows |
|---|---:|---|---|---:|
| `BUILTIN_FUNC_SPECS` | 45 | 12: `__import__`, `delattr`, `getattr`, `globals`, `hasattr`, `isinstance`, `issubclass`, `len`, `locals`, `open`, `setattr`, `vars` | `pow`, `round` (they always keep the live callable) | 31 |
| `BUILTIN_TYPE_TAGS` | 22 | 15: the 12 shape types, `classmethod`, `staticmethod`, `property` | `memoryview` (value reads only, live unless proved); `BaseException`, `Exception` (counted with the exceptions) | 4: `type`, `object`, `slice`, `super` |

`eval` and `exec` are catalogued already and are not in either table: they have
no named call lowering, so the gate does not touch them. `__import__` keeps its
row; its call lowering is the fallback `BUILTIN_FUNC` when proved and the
dynamic call otherwise.

These catalogued names keep their identity and only gain the gate: `globals`,
`locals`, `vars`, `getattr`, `setattr`, `delattr`, `hasattr`, `classmethod`,
`staticmethod`, `property` (item 2), and `locals` and `__import__` (item 3).

Supported targets are CPython 3.12 and newer, so every exception added before
3.12 (`ExceptionGroup`, `EncodingWarning`) exists on every target. The
frontend's availability authority (`_builtin_exception_is_available`) gates two
spellings: `PythonFinalizationError` (3.13 and newer) and `WindowsError`
(win32). They get no identity, so their reads stay live on every target, as
they are today on targets without them. On 3.13 a `PythonFinalizationError`
read and on win32 a `WindowsError` read become live reads; this lane accepts
that cost for two rarely read names. The availability gate still applies first
in every path that uses it (class bases, construction), so a target without
the name raises `NameError` as before. A catalog row for them would claim a
binding that is absent on some targets. The aliases `IOError`,
`EnvironmentError` (and `WindowsError`) name the `OSError` class, but each
spelling is rebound on its own, so each catalogued alias has its own row.

Sites that test a builtin spelling for another reason keep their behavior:

- `_maybe_record_local_intrinsic_wrapper` (`callable`, `globals`) recognizes a
  wrapper shape and lowers nothing from the builtin.
- `attribute_access.py` and `analysis_collect_static.py` read
  `globals`/`locals`/`vars`/`setattr`/`delattr` calls only to stay
  conservative.
- `assert` raises through CPython's `LOAD_ASSERTION_ERROR`, which loads the
  canonical class with no namespace read, so it is not a builtin read.
- `raise X` and `except X` read `X` as an ordinary name: item 3 covers them.
- Loop, comprehension and fused consumers already ask
  `_specializable_builtin_name`, the HF-226 authority. The inline reductions
  in `call_reductions.py` (`sum`, `any`, `all`, `min`, `max`) are reached only
  from the iterator dispatcher, so the dispatcher's gate covers them.
- Canonical objects that CPython also uses without a namespace read stay:
  the `type(x) is list` checks of `str.split` and loop typing
  (`call_dispatch_split.py`, `loop_lowering.py`), the metaclass result check
  in `classes.py`, the sequence and mapping checks of `match`
  (`pattern_match.py`, CPython's `MATCH_SEQUENCE` and `MATCH_MAPPING` use type
  flags), and the bare `except*` class in `statement_control_flow.py`.

### Prior art

- CPython 3.12 specializes builtin calls by object identity, not by name:
  `specialize_c_call` (`Python/specialize.c`) compares the callable with
  `interp->callable_cache.len` and `.isinstance` before it selects
  `CALL_NO_KW_LEN` or `CALL_NO_KW_ISINSTANCE`, and `LOAD_SUPER_ATTR`
  (`Python/bytecodes.c`) checks that the global `super` is the builtin type. A
  replaced builtin is a different object, so it gets the generic call.
- Molt's HF-226 section above: a closed-world exact identity or a guard's fast
  arm proves the read, and the named lowering keys on that proof. This
  section extends the same authority to every name; it adds no second one.

### Mechanism

1. **Catalog.** `python_identity_catalog.toml` gains one `[[builtin]]` row for
   each name in the inventory: 35 callables and types, 2 constants and 69
   exceptions. Each row appends one identity bit `BUILTIN_<NAME>` and one
   member guard bit `BUILTINS_<NAME>` (`<NAME>` is the spelling in upper case,
   for example `BUILTIN_VALUEERROR`), so no existing bit moves. `shape =
   false` for all; the shape family is unchanged. The generator already
   projects `BUILTIN_IDENTITIES` and `BUILTIN_NAMES_BY_IDENTITY` from the rows,
   and `_member_write_mask` already maps `builtins.<name>` writes to the row's
   guard and a computed member write to every guard. The generator gains one
   check: every name in the binding-guard table
   (`runtime/builtin_binding_guards.toml`) has a row, because the guard's fast
   arm proves a name and the dispatch below needs its identity.
2. **One typed proof query.** `_proven_builtin_identity(node)` returns the
   `PythonIdentity` that a closed-world exact read or an enclosing guard's
   fast arm proves, or None. `_proven_builtin_name` becomes its projection
   through `BUILTIN_NAMES_BY_IDENTITY`; both keep HF-226's two authorities.
3. **Call dispatch keyed on the proof.** `_try_emit_named_call` computes the
   proved identity of the callee once and passes it on. The dispatchers take
   `builtin: PythonIdentity` instead of `func_id: str`, and each branch tests
   that typed identity:

   | File | Function | Base test | New test |
   |---|---|---|---|
   | `call_dispatch_named.py` | `_try_emit_named_call` | `func_id == "abs"`, `in {"BaseException", ...}` and 14 more | `builtin is PythonIdentity.BUILTIN_ABS`, exception identities |
   | `call_dispatch_named_builtins.py` | `_try_emit_named_builtin_call` | `_named_builtin_unproved(node, func_id)` | dispatch only when `builtin` is not None |
   | `call_dispatch_builtin_scalar.py` | `_try_emit_named_builtin_scalar_call` | `func_id == "type"` and 8 more | `builtin is PythonIdentity.BUILTIN_TYPE` and 8 more |
   | `call_dispatch_builtin_iter.py` | `_try_emit_named_builtin_iter_call` | `func_id == "slice"` and 10 more | identity tests |
   | `call_dispatch_builtin_fallback.py` | `_try_emit_named_builtin_fallback_call` | `func_id in BUILTIN_FUNC_SPECS` | the proved name is in `BUILTIN_FUNC_SPECS` |
   | `builtin_guards.py` | `_named_builtin_unproved`, `_FRAME_REFLECTIVE_BUILTINS` | catalogued-only gate | deleted |

   `call_reductions.py` keeps its `func_id` parameter, which its only caller
   now derives from the proved identity.

   A read without a proof has no identity, so no builtin branch can match.
   It falls through to the class, function and local paths, which select a
   callee only from a source-class or source-function fact (`_class_reference`,
   `Func:` hints), never from a builtin spelling, and then to the live read and
   dynamic call that the chain already ends with. A proved read of `globals`,
   `locals` or `vars` keeps its frame-aware lowering; an unproved one is the
   dynamic call, which the probe shows is correct. `eval` and `exec` have no
   named lowering, and `__import__` follows the fallback rule. The dispatchers
   no longer receive a spelling, so a branch that tests one would have to reach
   back to `node.id`; review, not the type checker, guards that.
4. **One value authority.** `_emit_proven_builtin_value` lowers a proved read:
   a type tag to `BUILTIN_TYPE` (as today), an exception to `EXCEPTION_CLASS`,
   `NotImplemented` and `Ellipsis` to their constants, and a function to the
   live read. `_load_name_expression` deletes its spelling branches for these
   names (including `locals` and `__import__`); an unproved read is the live
   `MODULE_GET_GLOBAL`.
5. **Guards.** The guard model does not change. A guard-table name in a
   function gets a guard only when the flow does not prove it, and its slow
   arm is now the dynamic call. Bare `super()` keeps its exclusion from the
   call guard.

There is no new op, runtime entry or cache. Every backend already lowers the
operations named above. Persisted frontend records key on
`_frontend_semantic_tooling_fingerprint`, which digests all of
`src/molt/compiler_analysis` and `src/molt/frontend`
(`_FRONTEND_COMPILER_INPUTS`), so a catalog change invalidates them with no
schema bump, as HF-226's catalog change did.

### Invariants

- Every named lowering of a builtin read, call or value, implies a proved
  identity at that read. No name list decides correctness: a builtin without
  a row can never be proved, so it can only lose speed. (`assert` is not a
  builtin read; see the inventory.)
- Under a closed premise with no writer, outside
  `opaque_activation_sources` and `__builtins__` custody, every inventory read
  except the two target-gated exceptions is exact, so it lowers as on base and
  a function needs no guard for it.
- A catalog identity only adds proofs; it never removes the live path.
- Each exception spelling needs its own identity: `BUILTIN_NAMES_BY_IDENTITY`
  maps an exact identity to the one name the lowering selects, and a write to
  `builtins.ValueError` must keep only `ValueError` reads unproved. One family
  bit could name no class and would let one writer unprove every exception.
- The new identities are not shape identities, so they never set
  `callee_elision_safe` lowering (`CallFact.exact_builtin_name` projects shape
  identities only). Their call effects stay `UNKNOWN_EFFECTS` (the default arm
  of `_call_semantics`), and their operand escape is the default, as for
  `OTHER`. No other flow consumer tests them: the audited consumers are the
  `_call_semantics` arms (shape, intrinsic, namespace-reader, globals
  mutation, import machinery, `getattr`/`setattr` family), `callee_may_be` and
  `callee_is` (import call kinds), `python_dynamic_import_facts_required` and
  the source-callable identities of `module_graph_cache.py`; each tests fixed
  identities that this change does not add. The census checks the claim that
  discovery does not change.

### Costs

Compile time: per builtin read, the flow's builtin fallback computes a guarded
member identity instead of `OTHER | UNBOUND`: one dict lookup and two mask
operations. Identity masks widen from 82 to 188 bits and member masks from 51
to 157 bits (CPython integers of seven and six 30-bit digits). Persisted masks
are integers in the records, so no key layout changes.

Emitted code: a proved read in a function loses its guard call and slow arm.
An unproved read costs one namespace lookup and a dynamic call, as CPython's
generic path does. Reads become unproved only with a writer, in an opaque
activation, or under an open premise. A normal build has a closed premise for
every admitted module, but a module whose foreign writes include a computed
name has an open premise (`foreign_writes is None`), so its function reads
after a callback are unproved. Standalone compilation (the frontend called
without a module graph, as unit tests do; every `molt build` passes the graph
premise) has no premise. In both cases guard-table names keep their guard,
while the other inventory reads (exceptions, `dir`, `getattr` and the rest)
become live. The IR count below measures how many sites that is in a normal
build. No runtime state is added. The proof covers lowering only:
`BUILTIN_FUNC` and `EXCEPTION_CLASS` still find their object by spelling at
run time (see "Open siblings").

### Test plan

- `tests/test_frontend_builtin_binding_guards.py`: for one name per family
  (`type`, `ord`, `sum`, `sorted`, `abs`, `print`, `getattr`, `ValueError`
  called and read, `NotImplemented`), a `builtins` member writer gives the
  live read and no named operation; the closed premise with no writer gives
  the named operation with no guard. The repro's slow arm emits `TYPE_OF` on
  base, so the new test fails there. One closed-premise program with no
  writer reads every family in a function and must emit no
  `module_get_global` and no guard call for them.
- `tests/test_gen_python_identity_catalog.py`: every guard name has a row; the
  rows cover every `BUILTIN_FUNC_SPECS` name except `pow` and `round`, every
  `BUILTIN_TYPE_TAGS` name except `memoryview`, and
  exactly the `BUILTIN_EXCEPTION_NAMES` spellings that are present on every
  target, each present in `dir(builtins)` of the running interpreter.
- Differentials against CPython 3.12.16 on native, LLVM and WASM:
  - `named_builtin_replaced_repro.py`;
  - one program per dispatch family (`replaced_builtin_scalar_calls.py`,
    `replaced_builtin_iterator_calls.py`, `replaced_builtin_fallback_calls.py`,
    `replaced_builtin_constants.py`), plus `replaced_builtin_print.py` and
    `replaced_builtin_super.py`, which need their own output channel and
    class context. For each newly catalogued callable, type and constant in
    turn, the program replaces it at module level and through a `builtins.`
    attribute, reads or calls it from module and function scope, and
    restores it; a final `__builtins__` mapping replaces all of them for the
    functions defined after it. The lane first wrote one program per name
    (37); on the shared host each build took about eight minutes, so the
    family programs keep the per-name coverage in 6 programs;
  - `replaced_builtin_exceptions.py`: each of the 69 exception spellings is
    read and checked against `builtins.<name>` unreplaced, then replaced in
    the three forms. The spellings share one lowering, so one program covers
    them;
  - `proven_builtin_exception_identity.py`: with no writer, every proved
    exception read, in a function and at module scope, is the object
    `builtins` publishes under its spelling, and the ten constructions build
    that class;
  - `unproved_frame_builtins.py`: a writer that stores the same object
    (`builtins.locals = builtins.locals`) makes the reads unproved; `globals`,
    `locals`, `vars`, `dir` and `super` are then called at module scope, in a
    method, a comprehension, a generator, a coroutine and a closure;
  - `proven_class_body_builtins.py`: proved builtin reads in a class body
    before its first call, and live reads after it, select the objects
    `builtins` publishes.
- Census of the 144 programs, binary sizes and module counts for hello and
  `loop`, the five-pair primitive A/B, and a count of named-lowering operations
  against dynamic calls in the emitted IR of hello and `loop` on base and head
  (every admitted stdlib module included), which shows how many sites lose a
  proof in a normal build.

### Acceptance

The primitive A/B passes when no axis ratio rises beyond its noise bound. The
census passes when no program admits a module that base does not. Binary sizes
and the hello and `loop` module counts must not grow, and the IR count must
show no named-lowering site that becomes a dynamic call in a normal build
without a writer, other than sites in modules with an open premise, which the
lane reports by count. Every differential cell must pass. The catalog lands in
family commits (callables and types, constants, exceptions); if the census or
the IR count shows a change, the lane measures each family commit to find its
source before it lands.

### Implementation changes after review

- **Class bodies.** Keying the lowering on the proof made every class-body
  builtin read live, where base lowered it by spelling: HF-226 proves only
  `global` lookups, and a class-body read that misses the class mapping is a
  `class_global` lookup. `exact_builtin_name` now accepts `class_global`
  reads too. The flow
  gives such a read a builtin identity only when the class mapping cannot run
  code (`_namespace_can_call`: no `__prepare__` result, no reflection) and the
  class-local binding is unbound, so the proof needs no new fact. The flow
  withdraws it after the first call in the body, which may reflect the
  namespace; base lowered every class-body call after a call dynamically for
  the same reason (measured: identical live reads on base and head for
  `x = compute(); ns = locals(); ...`). `_builtin_read_replaces_guard` keeps
  `global` reads only: a class body is not an activation, so its proved shape
  calls keep the call fact's elision proof, as module code does.
- **Frame-reading builtins.** The differential runs showed a pre-existing
  gap: `locals()`, `vars()` and zero-argument `dir()` in a module-level class
  body return the module namespace, not the class mapping. Base and head
  lower a proved call there to `molt_globals_builtin` (measured on the
  frontend output of both), and a dynamic call reads the enclosing frame;
  base also fails an aliased call (`alias = locals`, then `alias()` in the
  body). `_FRAME_REFLECTIVE_BUILTINS` never covered a class body (base
  routes an unproved call to the dynamic path before named dispatch), so
  deleting it changes no class-body lowering. `unproved_frame_builtins.py`
  covers the function scopes and module scope, where both paths are correct;
  `proven_class_body_builtins.py` covers the other proved class-body reads.
- **`__import__` provenance.** The IR count showed two `__import__(...)`
  calls in the `loop` program (`_frozen_importlib.spec_from_loader`,
  `typing._require_importlib_util_module`) that base lowered to `BUILTIN_FUNC`
  and the head lowered to the dynamic call with no writer. The flow records a
  read of a canonical import callable (`SOURCE_CALLABLE_IDENTITIES`) as its own
  source origin, for import discovery, and `exact_builtin_name` refused every
  read with a source origin, a rule meant for star imports. So no
  `__import__` read could be proved. A star lookup now sets its own fact
  (`PythonExpressionFact.star_export_lookup`), and `exact_builtin_name`
  accepts a read whose only origin is its own import provenance. With no
  writer, `__import__(...)` lowers to `BUILTIN_FUNC` as on base; a member
  writer, a `__builtins__` writer or a star import keeps the live call.
  `replaced_builtin_fallback_calls.py` replaces `__import__` in the three
  forms.

### Open siblings

- Class construction (HF-803 B) records its implicit `__build_class__` read
  after decorators and before bases/keywords. A proved canonical read retains
  inline construction. Otherwise the existing binding guard admits the fast
  arm, and its slow arm reads only the executing frame's builtins and checks
  the exact public object. Missing bindings raise `NameError`; noncanonical
  and direct builders raise the static-class-model `TypeError` specified by
  [spec 0216](../spec/areas/compat/contracts/dynamic_execution_policy_contract.md).
  Replace-then-restore remains supported; this adds no body-callable ABI.
- Class-base classification (HF-803 A) now uses the same proved builtin
  identity as named lowering. `_base_class_reference` creates a builtin MRO
  entry only from `_proven_builtin_identity`; exception classification consumes
  that proved MRO. The implicit language `object` base is not a source read.
  `class_replaced_exception_base.py` checks replaced exception/type bases with
  a metaclass: the old classification skipped its `__prepare__` calls.
- Class bodies (HF-804) execute in their own namespace frames. `locals()`,
  `vars()` and zero-argument `dir()`, including aliases, observe that frame's
  live prepared mapping. Builtins are captured before base/keyword evaluation;
  normal and exceptional body exits pop only that class frame. Namespace
  storage may be elided only when the body proves no Python callbacks and no
  namespace reflection; reflection of such a traceback frame is excluded by
  spec 0216. The two `class_body_*namespace_builtins.py` differentials cover
  mapping identity, write-through, nested/decorated/local classes and capture.
  A materialized namespace does not by itself require dynamic metaclass
  construction: proved bases/metaclass use the existing guarded constructor
  with the final mapping, keeping compiler layout attributes out of aliases
  of `locals()`. Class location ownership is independent of lexical lookup
  scope; callback and exception paths retain the class code's source sites.
- A parameter whose default reads a builtin without a catalog identity
  (`memoryview`, `pow`, `round`) inherits the default's `OTHER | UNBOUND`
  identity, so each read of it reloads the frame home and checks for an
  unbound value (measured: `def f(*, category=memoryview)`). A parameter is
  always bound at entry; the flow can drop `UNBOUND` from formal bindings.
  Speed only. Not in this lane.
- `BUILTIN_FUNC` and `EXCEPTION_CLASS` still find their object by its
  spelling at run time (`lookup_builtin_name`, `exception_type_bits`). A typed
  runtime handle for each catalogued builtin would remove those lookups; it is
  a runtime design, not part of this proof.

### Review record

Round 1 (egm-design and egm-implementation-readiness, Sonnet, design file
only): ten and fourteen findings, no blockers. Fixed in this text: the
changed-function table, the inventory method and the `BUILTIN_FUNC_SPECS`
accounting, the version and platform rule for exceptions, the qualified
exactness invariant, `callee_elision_safe` and operand escape, cache
invalidation through the tooling fingerprint, the corrected mask widths,
named differential files with a frame-builtin differential for every scope
kind, the IR count of sites that lose a proof, the staged fallback if the
census changes, the HF-226 text that this section supersedes, the narrowed
status and the `__build_class__` sibling. Answered, not adopted:

- A source lint against spelled comparisons: the dispatchers now take a
  `PythonIdentity`, so the type checker enforces it, and project policy
  removes scraping audits that the type system covers.
- A per-name exception program: the 69 spellings share one lowering, and the
  one program reads each spelling by name and checks it against
  `builtins.<name>`, which catches a wrong table entry per name.
- Staging the catalog over several lanes: HF-226's census rule is per change,
  not per identity; this lane runs it once and splits only if it fails.
- A version field per exception row: every non-gated spelling exists on every
  supported target (3.12 and newer); the generator test checks it.

Round 2 (egm-zoom-out and egm-codebase-details, Sonnet, design file only):
ten findings each. The codebase reviewer marked two blockers, both about the
`BUILTIN_FUNC_SPECS` accounting: `input` and `breakpoint` are not in that
table (it has 45 names), but `eval` and `exec` are catalogued already, which
the text had wrong. Fixed: the partition table, `eval`, `exec` and
`__import__` after the exemption is gone, `memoryview`, the inline
reductions and the canonical-object sites, the alias rows, the audited mask
consumers, open premises from computed foreign writes, the target-gated cost
as an accepted cost, the per-name exception identity reason, the no-writer
test, family commits, the softened type-checker claim, the lowering-only scope
of the proof and the class-base sibling. Not adopted: dropping the
changed-function table (round 1 asked for it), and a standalone IR bound
(standalone compilation is the unit-test entry, not a shipped mode).

### Results of this lane

Measured 2026-11-05 on macOS arm64 against origin/main 6cbf288f59, with
CPython 3.12.16 as oracle and denominator.

- **Primitive A/B** (`tools/perf_scoreboard.py primitives`, retired 2026-11-10 for
  `instructions measure`; five pairs per
  leg, legs run separately, frontend lowering cache disabled in both). No
  axis rises beyond its noise bound. The largest rise is 0.93%
  (`tuple_unpack` startup, bound 20.3%); the largest per-operation rise is
  0.28% (`reduce_ex`, bound 26.1%). A proved read in a function loses its
  guard: `id` per operation goes from 0.549 to 0.452 times CPython (0.823x),
  `memo_get` from 1.446 to 1.369 (0.947x), `memo_set` from 1.247 to 1.143
  (0.916x).
- **Binaries and modules.** hello stays at 13,505,480 bytes; `loop` goes from
  32,269,752 to 32,220,216. hello admits 7 modules and `loop` 29 on both,
  with identical module-registry digests.
- **Emitted IR** (hello and `loop`, every admitted stdlib module). In `loop`,
  guards go from 281 to 266, named operations from 1,362 to 1,420, and live
  builtin reads from 782 to 704. One site gains a live read: `__future__`
  reads `globals` in a module-level loop that writes `globals()[name]` with a
  computed name. That write can bind any global, so the read is unproved, as
  CPython's semantics require. Seven parameter reloads leave `warnings` and
  `typing`: base gave a default that reads an uncatalogued builtin
  (`category=Warning`) the identity `OTHER | UNBOUND`, and the parameter
  inherited the possibly-unbound check (see "Open siblings").
- **Census.** Module-graph discovery of the 144 census programs admits the
  same modules on main and on this lane: 2,226 admissions each, no program
  gains or loses a module, no refusals. The `__import__` provenance change
  reads no fact that discovery consumes.
- **Differentials.** The 11 programs pass on native, LLVM and WASM against
  CPython 3.12.16 (33 cells; native and LLVM through `molt_dev.py
  difftest`, WASM through `tests/molt_diff.py`). On main the repro prints
  `replaced <class 'int'> 97`.

## Finite string sets for computed names (HF-1306)

### Problem

A computed name with no literal prefix or suffix spells `Unknown`. The row
producer then records the write with no name and no bound, and every reader
takes the widest answer:

- A namespace-write key with no name on `builtins` writes every member,
  `__import__` included. `ImportRedirects` turns it into a global writer, and
  every import of the program "may be redirected".
- A computed member store with no bound writes every identity-sensitive member
  name (`computed_member_writes`).
- A `getattr`, `hasattr` or `delattr` with no member name selects the owner's
  reflected builtins and takes unknown effects.

One site shows the cost. `gettext.py:375` (CPython 3.15.2 `gettext.py:334`)
is `NullTranslations.install`:

```python
allowed = {"gettext", "ngettext", "npgettext", "pgettext"}
for name in allowed & set(names):
    builtins.__dict__[name] = getattr(self, name)
```

`argparse`, `getopt`, `email`, `importlib.resources`, `unittest`, `zipfile` and
`mimetypes` import `gettext`: 51 of the 723 modules in `src/molt/stdlib`. On main
25c2ad5ed1, adding `import argparse` to a program takes its static module cells
from 28 eligible of 30 to 0 of 54. A loop that reads a module global goes from
12.0 to 90.9 Ir per iteration on Cranelift and from 6.0 to 53.9 on LLVM
(molt-linux, release, callgrind).

### The fact

One fact: the finite set of strings an expression can evaluate to. The lattice
is a finite set of exact strings; join is union; top is `Unknown`. `Exact(s)`
is the one-element set. `Bound` stays the existing prefix, suffix and length
spelling. A finite set's `Bound` is the existing `StringBound` join of its
members (common prefix, common suffix, least length), so a reader that takes
only a bound keeps working.

`StringSet` (`molt-discovery/src/string_set.rs`) is its one form. It has two
producers. `string_spelling_with_facts` reads syntax before any value is
solved, and gives a `OneOf` result. The closed world reads the solved value
(`Results::closed_strings`): a join keeps the union of its members up to 32
names, and one unknown side or a larger union is top. The largest set in pinned
3.12.16 Lib has 15 names (40 sites). The largest in the differentials has 30
(144 sites). The transfer checks the frame-locals premise itself
(`CallbackWritable`), so a set of several names is top once the graph has such
a writer. No second spelling function exists. A reader that cannot carry the set's premises (below)
reads `OneOf` as `Unknown`; the match on `Spelling` names that arm, so no
reader takes a set by accident. Every reader of a computed name reads it:

| Client | Site | Reads today | Reads after |
| --- | --- | --- | --- |
| Namespace-write key | `namespace_use`, `item_write` | literal only | `OneOf`: one named row per member |
| `sys.modules` key, guarded import name | `import_binding`, `guarded_import` | `Exact`, `Bound` | unwired: reads `Unknown` (0 sites) |
| `setattr`/`delattr` on a module | `"setattr" \| "delattr"` | `Exact` | `OneOf`: one named row per member |
| `setattr`/`delattr` on another owner | `setattr_store`, `attribute_writes` | a literal | value set: one write per member |
| Mapping element key | `Subscript`, `.get`, intrinsic entry reads | a literal | value set: one key set |
| Import name | `import_call` | a literal, or names seen in one activation | value set: one graph root per member; the call stays bound at run time |
| Computed member store | `member_store` | `Exact`, `Bound` | `OneOf`: one named store per member |
| `getattr`/`hasattr`/`delattr` member name | `reflective_member_call` | the transfer's literal value | value set: one attribute selection per member, joined |

Census (AST prototype of these rules; non-literal names only). Pinned Lib: 583
files. `src/molt/stdlib`: 724. The 77-program corpus: 0 non-literal sites.

| Client | Molt stdlib sites | Finite after |
| --- | --- | --- |
| namespace-write key | 28 | 1 (`gettext.py:375`) |
| `sys.modules` key, guarded import | 18 | 0 |
| setattr/delattr on a module | 0 | 0 |
| computed member store | 44 | 3 (`contextlib.py:96`, `unittest/mock.py:159`, `urllib/request.py:311`) |
| `getattr` name | 98 | 7 (including `argparse.py:884`, `:1847`) |
| `hasattr` name | 13 | 1 |

Frequency is counted in programs, not sites: the one key site removes every
static cell from each program that imports `gettext`.

### Transfer rules

Each rule gives a set or top. The fact is a may-set over all paths.

1. A `str` literal is its one-element set.
2. A set, list or tuple display, or `frozenset`, `set`, `tuple` or `list` of
   one such argument, is a container. (`sorted` is not: the graph has no
   canonical member for `builtins.sorted`, so a write to it is not a premise
   the graph can check.) Its member set is the union
   of its elements' sets; a starred element gives top. Builtin constructors
   count only when the name resolves to the builtin (the binding flow's exact
   builtin certificate).
3. `a & b`: the member set of either finite operand (both finite: their
   intersection). `a - b`: the member set of `a`. `a | b`: the union; top if
   either is top.
4. Iteration: the target of `for x in c` and of a comprehension over `c` takes
   the member set of `c`.
5. A name bound exactly once in the body (assignment, loop target or
   comprehension target) takes the set of that binding.
6. `x if c else y` is the union.

A name or container gives top when, before the read on any path:

- it is bound more than once, by an augmented assignment, a `del`, a walrus,
  an `except ... as`, an import, or a `global` or `nonlocal` declaration;
- it is mutated: `add`, `update`, `discard`, `remove`, `pop`, `clear`,
  `append`, `extend`, `insert`, `setdefault`, any `*_update`, an augmented
  operator, or an item store or delete;
- it is passed to any call other than the rule 2 constructors, stored in an
  attribute, yielded, returned or captured by a nested scope;
- it is a module global (another module may rebind it).

Every rule has one negative unit case in `namespace_summary.rs`: the same
shape with the spoiling operation gives `Unknown`.

A `str` is immutable, so passing the string name to a call (`getattr(self,
name)`) does not change it. Only a rebinding changes it. Containers are
mutable, so any use outside the rule 2 to 4 positions gives top.

### Operator dispatch

`a & b`, `a - b` and `a | b` mean set algebra only when both operands are
exact sets. `set.__and__` returns `NotImplemented` for a non-set operand, and
then the right operand's `__rand__` decides the result. So rule 3 applies only
when each operand is a set display or a call of the builtin `set` or
`frozenset` (directly, or through a name bound once to one). Otherwise it
gives top.

A call of `set`, `frozenset`, `tuple` or `list` means the builtin only while
no code rebinds that name. The module binds it nowhere (a syntax fact the
producer checks). No write reaches the `builtins` member, and no write may
give any module namespace that name, which would shadow the builtin in the
writing module. The last two are graph facts. The row carries no writer
module, so the join checks every module namespace: a computed-name write to
any module voids the premise.

### Graph premises of a set

A set can rest on two facts that only the graph knows:

1. no frame-locals writer can rebind the local it reads (see below);
2. no write reaches a builtin it calls (`builtins.set` and the others).

A row that the set narrows carries these premises (`NamePremises` on the
wire: whether it reads a local binding, and the builtin names it calls). The
join is monotone, so resolution needs no retraction. A named write is a subset
of the same row's computed-name write. When a graph fails a group's premise,
the join adds the group's computed-name projection to what it already holds.
The result equals the widened answer.

- `graph_python_namespace_writes` walks the rows by name. It checks each
  group against the walk's own facts, to a fixpoint. It keeps the groups that
  hold as `ConditionalWrites(premises, widened)`.
- `PythonGraphNamespaceIndex.merge` holds those groups. After each merge it
  folds the widened projection of every group the merged graph now voids.
  `ImportRedirects`, members and named writes are all read after that fold,
  so they need no conditional form of their own.

### Frame-proxy rebinding

PEP 667 lets code holding a frame write its fast locals
(`sys._getframe(1).f_locals["name"] = "__import__"`). A set that rests on a
local binding holds only while no frame-locals writer can reach the frame. The
graph already applies this rule to local definition stores
(`_escape_writes(..., frame_locals_can_rebind)`). A row whose name set comes
from a local binding carries that dependence. The graph join reads the set
only when the graph has no frame-locals writer; otherwise the row reads as an
unknown key, as today. The producer cannot decide this alone, because the
frame-locals writer is a graph fact.

The mapping-alias keys of `MappingFlow::alias_keys` need no such condition. A
frame proxy can rebind a mapping alias only to another namespace mapping, and
every expression that yields one (`globals()`, `vars(m)`, `m.__dict__`,
`fn.__globals__`, `frame.f_globals`) already records a reflection row, which
widens the graph. A string needs no producer that leaves a row: a literal is
enough. That asymmetry is why the set fact carries the condition and the alias
keys do not.

Native code is a frame-locals writer. The premise already treats a program
with native artifacts so (`native_code`). Because the program fact is one
fact of the graph, the discovery owner merges it once as
`NATIVE_FRAME_LOCALS_WRITES`, a batch whose only fact is that writer. A batch
read as a whole graph with `native_code` folds the same way.

The rule the Rust join (`molt-discovery/src/namespace_graph.rs`, at the stack
tip) must carry is the same: a row whose name set rests on a local binding, or
on a builtin it calls, contributes its named writes only when the graph has no
frame-locals writer and no write to that builtin. Otherwise it contributes an
unknown-key write. The regression test is that a program importing `argparse`
has more than zero eligible static module cells.

### Finding for the convergence work: two row paths for one mapping write

At the stack tip, `owner_scans/program/filesystem/namespace.rs` writes a namespace row for one
`Mapping.write` site twice. One row comes from closed-world demand (`:125`, `mapping_writes`). The
other comes from the summary's `foreign_writes` (`:152-196`).
Both exist because they see different receivers. The summary sees a mapping it can spell
(`builtins.__dict__[k]`, `globals()[k]`). Demand follows a mapping value through aliases, calls and
parameters, which syntax cannot. So neither subsumes the other in general. Where the summary spells
the receiver, the demand row duplicates it. This lane keeps both, and both read the one string-set
producer. Merging them is convergence work.

### Follow-up: a third spelling of the row wire

The generator (`tools/gen_backend_protocol.py` from `runtime/backend_protocol.toml`)
writes the Rust and Python decoders of `NamespaceWriteRow`. A third, hand-written
spelling of the same row persists summaries in caches:
`python_namespace_write_payload` (`src/molt/compiler_analysis/python_namespace_writes.py:177`)
and its validator `decode_python_namespace_write` (`:198`, with
`_decode_name_premises` at `:334`). `src/molt/cli/syntax_facts.py:588` rebuilds
that list from the generated type. Its readers are `src/molt/cli/module_graph_cache.py:374`/`:421`
and `src/molt/cli/python_source_closure.py:487`/`:511`. This lane extends it by one
field and bumps both cache schemas. The generator should own the persisted form
too; that change is separate work.

### Soundness of `&` under `str` subclasses

The fact claims dictionary-slot equivalence: each value hashes and compares
equal to one member. Namespace dictionaries and attribute lookup select a slot
by exactly that test. `a & b` iterates the smaller operand and keeps that
operand's objects. So an element may be a `str` subclass from `names`. It
survives only if its hash equals a member's hash and its `__eq__` holds. It
then selects that member's slot. A guard like `name in ("A", "B")` is not a
rule here: a tuple test uses `__eq__` alone, so a lying subclass passes it
(see the `typing_extensions` case above).

### Proof

- Keys: the argparse A/B on main (eligible back to 28 of 30; loop Ir back to
  12.0 and 6.0). A differential that calls
  `translation(...).install(["gettext"])` and then calls the installed builtin
  matches CPython 3.15.2. The program's writable builtins are the four members.
- Member stores: `contextlib.py:96` gives `computed_member_writes` five named
  writes instead of every identity name. A differential reads `__name__`,
  `__qualname__` and `__doc__` of a wrapped function. A second differential
  writes a class's identity name through the same loop.
- `getattr`: `argparse.py:884` and `:1847` select named members. A
  differential drives both: a parser with a custom action and a subparser.

A client whose proof fails stays unwired: it reads top, as today.

## Own-namespace effect table (HF-1189)

### Problem

A module that calls `globals()` loses static cells. Slice 7 (181aad84e7) deleted HF-844's
one-shape admission because the Rust emitter did not lower it: a cell module ran a real
`dict.pop` and missed the cell. 174 stdlib glue modules end with
`globals().pop("_require_intrinsic", None)` and lost their cells.

### The table

`namespace_summary::own_namespace_delete` is the table. The namespace summary admits a use only
through it, and both initializer emitters lower only the statements it admitted. It has one
row today:

| Use of the module's own `globals()` | Effect | Lowering |
| --- | --- | --- |
| `globals().pop(k, d)` as a statement, at module scope | deletes `k` if bound | evaluate `k` and `d`, then `module_del_global_if_present(k)` |

Every other use reaches the mapping at its line, as before: `pop` with its value used, `pop(k)`
(raises `KeyError`), `del globals()[k]`, `globals()[k]`, `get`, `in`, `setdefault`, `update`,
iteration, a call argument, a store, an alias. The table lists no reach: a reach needs no row.
The key must be a finite string set (`crate::string_set`); a literal is a one-element set. The
default's form does not matter: CPython evaluates it before the call, so the lowering evaluates
it for its effect.

### Who decides

1. **Summary (per source).** A module-scope, executing `globals()` call that is a table row
   with a finite key records an `OwnNamespaceDeleteRow` (statement, line, key set) instead of
   a reach. Its names are initialization writes, as for any immediate item write. The
   summary's `own_namespace_line` covers only uses outside the table.
2. **Program (lowering plan).** A row reaches no mapping only while `globals` is the builtin
   in that module and the key set's premises hold. The plan already proves each module's
   builtin reads (`builtin_bindings::lowering_fields`: no own binding, `global` declaration,
   star import or foreign write reaches the name) and holds the premises the graph voids
   (`GraphWrites::settle`). A proven row goes to `ProgramLoweringModule.own_namespace_deletes`.
   An unproven row is a reach: its line joins `own_namespace_line`. The cells decision reads
   only that joined line.
3. **Emitters.** The list reaches the Rust initializer through
   `ProgramInitializerContext.own_namespace_deletes` and the Python frontend through
   `PythonOwnNamespaceWrites.deletes` (part of the worker payload and the lowering identity).
   Each lowers exactly the listed statements; the list holds only module-scope statements. Admitted rows and
   lowered rows are one set, decided once. The Python frontend lowers a literal key; a
   computed key there is an internal-invariant rejection, because it would have to forget each
   name of the set from its binding state.

No reader re-derives admissibility. Each emitter tests membership of the statement's
location in the list; the Rust initializer then calls `own_namespace_delete` only to find the
key and default nodes of a statement the list already holds.

Soundness by construction: the summary decides every use of the module's own `globals()` value
in one place (`Collector::visit_call`). A use that is not a direct table row with a finite key
reaches the mapping at its line. An alias is such a use: `g = globals()` reaches at the
assignment, whatever `g` does later (`tests/test_python_namespace_writes.py`,
`test_own_namespace_reach_is_any_use`).

### Deviations from the approved design (2026-12-17, accepted by the integrator)

1. **The flow lives in the summary and the lowering plan, not the closed world.** The approved
   design routed own uses through the closed world's mapping origin. The closed world gives a
   `globals()` mapping an origin (`ElementProtocol::ReflectedGlobals`,
   `closed_world/transfer/operations.rs`, the argument case) only when the mapping is passed
   to a call, to follow it across formals. A module's direct use of its own mapping never
   enters that flow; the summary sees it. The identity proof the lowering needs is the
   program's builtin proof, which sits beside the lowering plan. The property the design
   wanted holds: admitted rows and lowered rows are one list.
2. **Both emitters lower the list.** The approved design named the Rust initializer. The tip
   still lowers 20 of the 28 module bodies of the witness program in the Python frontend
   (`math`, `os` and `typing` among them), and 8 in the Rust initializer. The first build
   lowered in the Rust initializer only; the witness then showed those three modules
   cell-eligible with `_require_intrinsic` still bound. The Python `visit_Expr` branch dies
   with the last Python-lowered initializer; its deletion belongs to the slice that ends
   Python lowering.

### Convergence finding: two entries for one `globals()` value

A `globals()` value now has two entries. The namespace summary decides a module's direct use
of its own mapping (this table). The closed world's `ReflectedGlobals` origin follows the
mapping when it is passed as a call argument. The closed world cannot take the direct use yet:
its transfer records an origin only at the argument boundary, and its answer reaches the
lowering plan after the summary's own-namespace line is consumed by the cells decision. One
entry needs the closed world to produce the origin at the `globals()` call itself and to answer
"every consumer is a table row" per module. Not built here.

### Alias

`g = globals(); g.pop(...)` is the general mechanism with one source unwired. The table reads
the direct consumer of the `globals()` call. An alias's uses are other consumers, and so
reaches. Count: 0 aliases in the Molt stdlib; 5 in CPython 3.15.2 Lib (3 function-scope and 2
module-scope assignments of `globals()`).

### Open item: module-scope key sets stay top

`for _name in ("a", "b"): globals().pop(_name, None)` at module scope stays a reach.
`string_set` reads a module-scope name as top: a foreign attribute store or a function's
`global` declaration can rebind it. The premise these sets need is "no foreign writer and no
`global` declaration writes this module name". The namespace graph already knows the foreign
writers; the summary knows the `global` declarations. 6 stdlib files (10 uses) wait for it.

### Census (2026-12-17; the tip's Molt stdlib and pinned CPython 3.15.2 Lib; tests and idlelib excluded)

- **Molt stdlib:** 261 `globals()` uses in 206 files.
  - Module-scope `pop(<literal>, <constant>)` with the value unused: 180 uses, 171 files.
  - `pop(_name, None)` inside a module-scope `for _name in (<literal str tuple>)`: 10 uses.
  - Function-scope `get(<literal>)`: 9. `in` with a literal key: 4.
  - Stores: 5 module-scope with a name key, 5 function-scope with a name key, 4 with a literal key.
  - Other: 2 deletes with a name key, 2 loads with a literal key, 2 loads with a computed key.
  - `globals()` passed to a call: 25. `update`: 4. Comprehension use: 2. `keys`: 1.
- **Files:** 148 files use only the literal pop and lower with the row above. 6 more add a
  module-scope set pop (above). 12 more use only bounded keys but need new operations:
  `k in globals()` (6 sites), `globals()[k] = v` (8), `del globals()[k]` (3) and
  `globals().get(k)` (4, function scope). 42 files keep a real reach: `globals()` passed to a
  call (25), a store with an unbounded key (10), another attribute (5).
- **CPython 3.15.2 Lib:** 38 uses in 24 files, almost all reaches: `update`, `items`,
  function-scope loads by name, aliases. One value-used `pop`.

### Next operations

One primitive serves the 12 waiting files: a module global load that returns the `Missing`
sentinel instead of raising. Before adding it, check what TIR has: `module_get_global` is one
runtime call that reads the module, falls back to builtins and raises `NameError`, so it is
not composed of a missing-yielding load. `global_slot_get` and the static cell loads read a
layout slot by index; every waiting key is a literal, so it has a slot. If a slot load already
yields `Missing` for an unbound global, the three bodies compose from it and no primitive is
added. Three late-TIR bodies sit over it: is-bound (`k in globals()`),
get-or-default (`globals().get(k, d)`), and a delete that raises `KeyError` when the load is
missing (`del globals()[k]`). The store row lowers with the existing module global store.

### Proof

`tests/differential/basic/module_static_cells_literal_pop.py` matches CPython on Cranelift and
LLVM, with the witness module, `math`, `os` and `typing` cell-eligible. It covers a literal pop
of a bound and an unbound name, a conditional pop, and a default with an effect.

## Tests

- `tests/test_python_namespace_writes.py`: every recognized construct, reads that are not writes, and
  object writes that are not namespace writes, driven through the Rust producer.
- `tests/test_python_binding_flow.py`: facts survive calls, imports and loops under a premise; an own
  `global` writer, own reflection, a foreign name and graph-written members each keep the conservative
  answer; the member mapping shares the direct-store authority.
- `tests/cli/test_cli_python_source_closure.py`: type-only imports stay out; a named foreign write and a
  package child named like the guarded flag each bring the import back; cached rounds re-analyze
  nothing; a dead relative import is a lexical edge.
- `tests/cli/test_cli_lowering_cache_tooling_scope.py`: the real lowering scope needs no whole-tree
  coverage and excludes the backend and command layers.
- `tests/test_python_namespace_graph.py`: admission-order-independent incremental joins, targeted
  deltas, unknown absorption and immutable premise snapshots.
- `tests/cli/test_cli_module_graph_discovery_authority.py`: exact CPython import oracles, late foreign
  and canonical-member writes, star exports, package children, uninspected owners, deferred-context
  wakeups and source-generation custody; warm scans reuse target parses.
- `tests/cli/test_source_scan_authority_closure.py`: original package-root custody
  across generated/native source views, strict joins and generation rejection,
  two-root namespace identity against an isolated CPython oracle, and cold/warm
  child inventory reuse without interpreting unused children.


When all state predecessors already hold the same immutable binding environment,
the storage join retains that environment before projecting roots or constructing
merge helpers. State interning still retains every parent, namespace epoch and
member invalidation. Later callback-domain growth and deletion witnesses project
through the joined state's own metadata; shared storage never grants freshness.
