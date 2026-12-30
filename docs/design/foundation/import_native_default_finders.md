# Native default import finders (HF-737)

**Status:** implemented; integration qualification remains open (section 13). The pinned bootstrap
modules now own the file finder and the file loaders (section 14).
**Owner contract:** [import system contract](../../spec/areas/compat/contracts/import_system_contract.md), section 1.
**Related:** [frozen module layer](import_bedrock_frozen_module_layer.md), HF-693 (finder code size), HF-297 (loader details).

## 1. Problem

This section describes the pre-migration baseline. Sections 3 and 13 describe
the implemented native defaults.

At bootstrap the runtime seeds `sys.meta_path = [BuiltinImporter]` and
`sys.path_hooks = []` (`runtime/molt-runtime/src/builtins/modules.rs`,
`sys_populate_bootstrap_metadata`). CPython's `PathFinder` and its two path
hooks are Python classes in `src/molt/stdlib/importlib/machinery.py`. They do
not exist until that body runs. So the first meta-path walk
(`importlib_find_spec_impl`, `platform_importlib_ffi/find_spec.rs:78`) first
calls `importlib_complete_initial_defaults` (`reload_bootstrap.rs:342`). That
function executes the machinery body, and the body calls
`molt_importlib_ensure_default_meta_path(globals())`. The intrinsic appends
`PathFinder` and the default hooks, but only while each list keeps its bootstrap
backing epoch (`extend_if_epoch`, `object/list_mutation.rs:1015`; cancellation
at `reload_bootstrap.rs:565-581`).

This has two defects.

- **Cost.** Every program with a cold import runs the machinery body, even when
  the catalog finder (`BuiltinImporter`) serves the module. The HF-737 ledger row
  attributes 15.2M instructions to the machinery body (macOS arm64 release,
  2026-11-02 profile; 36% of it is function setup). Step 1 (8d3e1e3147) already
  removed the eager `importlib.util` import, so the remaining admission cost is
  the machinery body plus what that body imports. The A/B in section 8 measures
  base and head on one base commit; older ledger numbers come from different
  commits and are context only.
- **Semantics.** `sys.meta_path` before the first import holds only
  `BuiltinImporter`; CPython holds three finders. A program that mutates
  `sys.meta_path` or `sys.path_hooks` before its first import never gets
  `PathFinder` or the default hooks, because the epoch check cancels
  completion. A later trigger cannot fix this: design reviews rejected it because
  it loses `PathFinder` after `sys.meta_path.append(F)`. A microbinary without the
  machinery source never gets `PathFinder` at all
  (`initial_machinery_capability`, `reload_bootstrap.rs:335`).

## 2. Prior art

- **CPython 3.12.15.** `pyinit_core` runs `_bootstrap._install`
  (`Lib/importlib/_bootstrap.py:1538-1543`), which appends `BuiltinImporter` and
  `FrozenImporter`. `init_importlib_external` then runs
  `_bootstrap._install_external_importers` (`_bootstrap.py:1546`), which calls
  `_bootstrap_external._install` (`Lib/importlib/_bootstrap_external.py:1744-1749`):
  `sys.path_hooks.extend([FileFinder.path_hook(*supported_loaders)])` and
  `sys.meta_path.append(PathFinder)`. `_PyImportZip_Init`
  (https://github.com/python/cpython/blob/v3.12.15/Python/import.c) inserts
  `zipimport.zipimporter` at `sys.path_hooks[0]`. All of this runs from frozen
  code before user code, so no user mutation can precede it. The loader classes
  are frozen too, so `FileFinder.path_hook` captures them at bootstrap.
  `PathFinder` is at `_bootstrap_external.py:1438-1559`; `FileFinder.path_hook`
  at `:1680-1697`; `_NamespacePath._epoch` at `:1334` and its increment in
  `PathFinder.invalidate_caches` at `:1455`.
- **CPython 3.13+.** `_find_spec` copies `meta_path` before the walk
  (gh-130094); the import contract cites the pinned lines.
- **Bun and Deno.** Module resolution is native code in the runtime; no script
  runs to install the resolver.
- **GraalVM Native Image and Go.** Initialization that the build can fix is
  fixed at build or link time (family W in `docs/design/findings_prior_art.md`).

Adopt CPython's ordering: the default finders and hooks exist before any user
code, so nothing completes them later. Adopt Bun's mechanism: the finders are
native, so seeding them runs no script.

## 3. Mechanism

### 3.1 Classes

The runtime owns one more heap class, `PathFinder`. `FileFinder` is the class of the
pinned `_bootstrap_external` (section 14). The method bodies live in
`runtime/molt-runtime/src/builtins/platform_importlib_ffi/path_finder.rs`, next
to the helper they call (`importlib_enforce_extension_spec_object_boundary`).
The class is built in `builtins/types/compiled_loader.rs`, beside
`BuiltinImporter`, and cached in one new slot of the `types` runtime state
(`path_finder_class`), built once by
`init_cached_runtime_class_configured` with `ClassSemanticPolicy::heap(false, true)`
(mutable, subclassable, instances carry a `__dict__`), as `BuiltinImporter` is.

| Class | `__module__` | Members |
| --- | --- | --- |
| `PathFinder` | `_frozen_importlib_external` | `find_spec`, `_get_spec` (`classmethod` objects), `invalidate_caches` (`staticmethod` object) |

Each `classmethod`/`staticmethod` member wraps a `Function`-kind native callable
in a real `classmethod`/`staticmethod` object (`alloc_classmethod_obj`,
`alloc_staticmethod_obj`, `object/builders.rs:2030,2045`), so
`type(PathFinder.__dict__["find_spec"]) is classmethod` as in CPython.

`FrozenImporter` gains `find_spec` as a `classmethod` object that returns
`None`: Molt has no frozen bytecode, and the catalog serves CPython's frozen
names through `BuiltinImporter`.

The pinned `class` statements of `_bootstrap.py` and `_bootstrap_external.py` bind these classes
([native classes in pinned modules](import_native_class_binding.md)).

### 3.2 Bootstrap seeding

`sys_populate_bootstrap_metadata` seeds, in CPython order:

- `sys.meta_path = [BuiltinImporter, FrozenImporter, PathFinder]`
- `sys.path_hooks = [zip_hook, file_hook]`

**`zip_hook`** is a native function (`__name__` `_zip_path_hook`). For a `str`
path it applies today's rule: lower-case the path, map `\` to `/`, and raise
`ImportError("not an archive path")` unless it ends with or contains a `.zip`,
`.whl` or `.egg` segment. A non-`str` path raises the `TypeError` or
`AttributeError` today's `path.lower()` raises, through the same attribute call.
An archive path imports `zipimport` through the ordinary import transaction
(`importlib_import_module_impl` in `import_transaction.rs`) and returns
`zipimporter(path)`. `machinery.py:598` was the compiler's only static edge to
`zipimport`, so `zipimport` joins `_RUNTIME_IMPORT_SUPPORT_ROOT_MODULES`
(`src/molt/cli/module_import_scanner.py:32`). The closure of an importing
program keeps the same module set as today.

**`file_hook`** is a native function (`__name__` `path_hook_for_FileFinder`). A call
runs `FileFinder.path_hook(*_get_supported_file_loaders())(path)` of the pinned
`_bootstrap_external`, as CPython's `_install` builds its hook, and loads that module
when no import has (section 14).

### 3.3 Method bodies

The bodies port today's Python bodies in `importlib/machinery.py`. Each rule
below is explicit because a port can lose it silently.

- **Fresh reads.** Every use reads `sys.path_importer_cache`, `sys.path_hooks`
  and `sys.path` from the interpreter `sys` module again, as the Python body
  does. No borrowed pointer or Rust reference is held across a callback; each
  held value has an owned reference (`ExceptionValue`).
- **Iteration.** `path` and `sys.path_hooks` are iterated with Python's live
  iterator protocol (`OwnedIterator`), so a hook that mutates them sees the same
  effects as in Python.
- **`PathFinder._get_spec(cls, fullname, path, target=None)`.** For each
  entry: skip non-`str`. Map `""` to the current directory: admit operation
  `OsGetcwd`, then read the directory; a `NotFound` error skips the entry and
  caches nothing. From 3.14 a `PermissionError`, also the one of a denied
  capability, does the same. Any other error raises the `OSError` that
  `os.getcwd` raises. Look up `sys.path_importer_cache[entry]` with a generic subscription
  that catches only `KeyError` (`lookup_namespace_item`). On a miss, call each
  hook in order; only `ImportError` rejects a hook; store the result, `None`
  included, with a generic item assignment. Skip a `None` finder. Call
  `finder.find_spec(fullname, target)` through attribute lookup; skip a `None`
  spec; apply extension admission
  (`importlib_enforce_extension_spec_object_boundary`); return a spec whose
  `loader` is not `None`; raise `ImportError("spec missing loader")` when
  `submodule_search_locations` is `None`; else extend the portion list. At the
  end return `ModuleSpec(fullname, None)` with `submodule_search_locations` set
  to the portion list.
- **`PathFinder.find_spec(cls, fullname, path=None, target=None)`.** Use
  `sys.path` when `path` is `None`. Call `cls._get_spec(fullname, path, target)`
  through attribute lookup, so subclass overrides apply. Return `None` when it
  returns `None` (CPython `_bootstrap_external.py:1532`). Return a spec with a
  loader. Return `None` for an empty portion list. Otherwise set `origin` to
  `None` and wrap the portions in `_NamespacePath(fullname, portions,
  cls._get_spec)` (section 3.4).
- **`PathFinder.invalidate_caches()`.** Take a list snapshot of
  `sys.path_importer_cache.items()`. For each pair: delete the key when the
  finder is `None`; else delete it when the key is not an import root; else call
  the finder's `invalidate_caches` when it has one. An exception stops the loop
  and propagates; earlier effects stay; the epoch does not advance. After the
  loop, increment the namespace epoch. The root rule is one pure Rust function
  with a flavor parameter. The POSIX flavor calls the key's `startswith("/")`
  method, so a bytes key raises `TypeError` and a non-string key raises the
  error its missing method raises, as today. The Windows flavor applies today's
  facade rule over the native `path_splitroot` components (drive plus root,
  `/` mapped to `\`, absolute when longer than one character and either UNC or
  ending in a separator; bytes and str both). The flavor comes from the runtime
  value of `sys.platform == "win32"`, not from `cfg`, so a macOS unit test covers
  both.

### 3.4 Loader classes and `_NamespacePath`

The loader classes, `NamespaceLoader`, `_NamespacePath` and `FileFinder` are the classes of the
pinned `_bootstrap_external`. A native body that needs one reads it from the completed
globals of `_frozen_importlib_external` (`external_global`), as CPython's code reads its own
globals. It loads the module when no import has. The support root of
`importlib_import_transaction` names that module, so the build holds it whenever a program can
reach a dynamic import. `PathFinder.invalidate_caches` adds 1 to `_NamespacePath._epoch`.

### 3.5 Retirement

The import-lock refusal after shutdown keeps its behavior and message
("interpreter import state is retired"). The state becomes one `AtomicBool`
(`import_retired`) in the platform state. `platform_clear_runtime_state` stores
`true` with `Release` ordering at the point where it retires the default
generation today: before it releases the environment mapping and the object
slots, so no finalizer can import. `importlib_acquire_import_lock` loads it
with `Acquire` before and after taking the lock. The flag holds no object, so it
adds nothing to the function's returned "released owners" bit; the declared
loader tuple does.

## 4. Settled decisions

**CPython-visible identity.**
- `[(f.__module__, f.__qualname__) for f in sys.meta_path]` before any import
  equals CPython 3.12: `_frozen_importlib.BuiltinImporter`,
  `_frozen_importlib.FrozenImporter`, `_frozen_importlib_external.PathFinder`.
- `importlib.machinery.PathFinder is sys.meta_path[2]`, and
  `_frozen_importlib_external.PathFinder is importlib.machinery.PathFinder`.
- `type(sys.path_hooks[1](d)) is importlib.machinery.FileFinder` for a
  directory `d`, so `isinstance` holds.
- `type(PathFinder.__dict__[name])` is `classmethod` for `find_spec` and
  `_get_spec`, `staticmethod` for `invalidate_caches`; `FileFinder.path_hook`
  is a `classmethod`.
- Known deviations that this change keeps: `sys.path_hooks[0]` is Molt's lazy
  archive hook, not `zipimport.zipimporter`; `PathFinder` lacks
  `find_distributions`, `_path_hooks` and `_path_importer_cache`; the empty
  `sys.path_hooks` warning is not emitted; `importlib.machinery.FileFinder`
  has CPython's own body.
- Known deviations that this change adds, each Molt-private or cosmetic: the
  native hook functions are `builtin_function_or_method` objects, not Python
  functions (their `__name__` matches CPython; `__qualname__` and `repr` follow
  Molt's native callables); the `sys.path_hooks[1]` hook has no
  closure.
- Gained: `FrozenImporter.find_spec` exists; programs that mutate the finder
  lists before their first import keep `PathFinder` and the default hooks;
  microbinaries have `PathFinder`.

**What `importlib.machinery` imports and re-exports.** It binds `PathFinder`
and `FileFinder` from `_frozen_importlib_external`, whose class statements bind the native
classes. The first form of this change deleted
`_default_path_hooks`, `_zip_path_hook`, its own `PathFinder` and `FileFinder`
bodies, the `_MOLT_IMPORTLIB_ADMIT_SPEC`, `_MOLT_IMPORTLIB_FILEFINDER_FIND_SPEC`
and `_MOLT_PATH_SPLITROOT` bindings, and the call to
`molt_importlib_ensure_default_meta_path`.
`__all__` is unchanged. `_frozen_importlib_external` receives both classes from
the runtime through its existing payload (`payloads.rs`), which now reads the
runtime classes instead of the facade; `_frozen_importlib_external.py` itself
does not change.

**The 3.13+ copy of `meta_path`** (`find_spec.rs:97-104`) is unchanged. The walk
no longer runs a completion step first, so the copy sees exactly the list the
bootstrap seeded or the user mutated, as in CPython.

**Molt-only errors.** The change deletes seven Molt-only error sites ("initial
import finders failed to initialize", "admitted machinery initializer is
unavailable", "admitted machinery body did not complete initial finders",
"default finder producer has no admitted source body", "default finder producer
does not own its defining globals", "default path hooks must be a list",
"default path hooks snapshot allocation failed"). It adds no user-facing error.
Two internal refusals guard runtime invariants that no Python program can
violate through the public API: a read of `_frozen_importlib_external` before its body
completed, and a malformed split in the Windows root rule. The compiler admits machinery whenever reached
Python code imports or calls an import entry point
(`_RUNTIME_IMPORT_SUPPORT_ROOT_MODULES`). The public import transaction is
reached only from compiled import sites and import calls (both scanned) and from
C-API imports of an admitted extension (whose program imports it). A typed,
site-naming error for excluded finder code belongs to HF-693, which owns dropping
that code. No new authority is needed.

**Capability outcomes.** A catalog miss now reaches `PathFinder` in every
program. Under a tier that refuses `os.stat` its hook refuses each entry, and the
miss is a `ModuleNotFoundError`, by the rule of the import contract.

## 5. Invariants

1. `sys.meta_path` and `sys.path_hooks` hold their defaults from the moment
   `sys` exists. No later code appends, repairs or cancels them.
2. A catalog hit of a module, a cached hit, a miss and any custom finder never
   execute `importlib.machinery`. Only a filesystem hit or a namespace package
   acquires it (section 3.4).
3. One class identity per finder: the runtime class is the object in
   `sys.meta_path`, in `importlib.machinery` and in `_frozen_importlib_external`.
4. Finder callbacks run under the same import lock and ordering as today. The one
   new ordering is the on-demand machinery execution of section 3.4, which runs
   at the consumer's point, after the finder that produced the hit returned.
5. Every path-entry, cache and hook operation happens in the order of today's
   Python body; each user callback runs once per visit.

## 7. Cost

- Bootstrap: two class constructions (about ten native function objects), two
  hook functions, two more list entries. No script, no I/O.
- Cached import: unchanged.
- Catalog hit: unchanged walk minus the completion step.
- Catalog miss: one native `FrozenImporter.find_spec` call, then the native
  `PathFinder` walk. Per `sys.path` entry: one cache subscription; on the first
  visit, the hook calls and one admitted `stat`; then one `find_spec` call.
  Today the same walk is Python code.
- Filesystem hit or namespace package: today's cost, plus a one-time machinery
  execution if no body has declared yet.

Pass criterion: `import tiny` drops by at least 10M instructions retired
(the machinery body is 15.2M) with peak RSS not higher; hello world stays within
1% (it has no cold import).

## 8. Phases and test plan

Phase 1 (one atomic change; splitting it leaves zero or two `PathFinder`
entries): names and intrinsics, native classes and hooks, seeding, the
machinery rewrite, the declare, deletion of the completion lane, regeneration.
Gate: `cargo build` and the touched Rust unit tests, `tools/generators.py check`,
then the differentials below on native.

Phase 2: the contract update, LLVM and WASM differentials, the A/B, and
`land --static-only`.

New differentials in `tests/differential/stdlib/`, each run on native, LLVM and
WASM against CPython 3.12:
1. `importlib_default_finders_identity.py`: before any import, the shape of
   `sys.meta_path` and `sys.path_hooks`; each finder's `__module__` and
   `__qualname__`; then an import of a sibling package (the "import tiny from a
   path entry" case) and the same shape after it; `PathFinder` identity across
   `importlib.machinery` and `_frozen_importlib_external`; the `classmethod` and
   `staticmethod` member types; `FrozenImporter.find_spec("x") is None`;
   `isinstance` of a hook result against `importlib.machinery.FileFinder`;
   `importlib.invalidate_caches()` returns `None` and keeps the lists.
2. `importlib_default_finders_append_first.py`: `sys.meta_path.append(F)` and
   `sys.path_hooks.append(h)` before the first import, then a sibling import and
   a missing import; `PathFinder` stays at index 2 and `F` sees the miss.
3. `importlib_default_finders_insert_first.py`: `sys.meta_path.insert(0, F)`
   before the first import, where `F` serves a virtual module; the module
   imports and the default finders follow `F`.
4. `importlib_default_finders_subclass.py`: a `PathFinder` subclass that
   overrides `_get_spec` (its `find_spec` honors it, and a `None` result gives
   `None`); `FileFinder.path_hook` on a subclass returns the subclass;
   monkeypatching `PathFinder.find_spec` changes the next import.

Required existing passes: `importlib_namespace_path_protocol.py` (epoch),
`importlib_find_spec_invalidate_caches_intrinsic.py`,
`importlib_cached_module_identity.py`, `importlib_find_spec_zip_source_intrinsic.py`
and the other importlib differentials on native and WASM; the Rust unit tests
of this change; pytest of the direct readers of every changed file.

Performance: instructions retired and peak RSS for `import tiny` and hello world,
base and head scratch checkouts built with identical settings, five interleaved
pairs with `/usr/bin/time -l`; binary size recorded.

## 9. Unverified cells

- Windows: the root rule's Windows flavor runs in a macOS unit test only; the
  native `path_splitroot` edge cases need a Windows host.
- Linux, WASI hosts other than the local WASM runner, browser hosts.
- Python targets 3.13 and 3.14 (the differentials run against 3.12).
- A `""` path entry with a deleted current directory, a refused `os.stat` or
  `os.getcwd` tier, and the machinery `None`/stand-in case before a physical
  filesystem hit: specified above, not run in this lane (an AOT build has no
  uncompiled source to hit; the stand-in case with a custom hook is covered by
  `importlib_cached_module_identity.py`).
- Free-threaded builds: they share the import lock; no new lock is added.

## 10. Out of scope

The inline-cache flush on every `def` (revisit after HF-747), `json` through
`marshal` (HF-744), the eager machinery import in `importlib/__init__.py`, and
HF-693's removal of finder code from microbinaries.

## 12. Discovery correction after native finder admission

Removing the old machinery body also removes its `zipimport` dependency. That
module's computed `sys.modules` mutation had accidentally hidden an imprecise
source-value transfer: dataclass initialization acquired a module dictionary,
and discovery treated acquisition as invocation of its entire namespace. The
native finder changes exposed that latent defect. Restoring the old forwarding
wrapper did not repair it; restoring the old machinery body merely masked it.

A module's `__dict__` data descriptor returns a live mapping without invoking
PEP 562. The source-demand worklist now represents that mapping separately from
its owner. Merely reading, retaining or discarding it does not invoke exported
functions. Selected lookup, mapping views and copies transport their actual
value provenance. Opaque exposure persists on the namespace owner so later
publications remain reachable. Destructive operations and owned-copy retirement
release possible contained instances through the existing destructor demand.
Unknown selectors remain conservative, and custom attribute protocols keep their
actual descriptor demands.

The intrinsic identity catalog declares the real native attribute-reader facet
and dataclass initializer facet. The returned initializer retains its globals,
builtins, defaults, annotations and closure as metadata, rather than executing
them during construction. Its existing immutable specification selects factories,
ordinary stores and post-init inputs. Invocation transports actual arguments,
defaults and selected global/builtin values into post-init formals, including
variadic formals. Member aliases and `__call__` preserve that invocation context;
late publications replay the existing candidate-demand incidences. A factory
binding is callable; an ordinary captured function default remains a value until
an actual consumer invokes it. Descriptor stores retain their conservative
callback boundary.

One catalog generates the specification field indices for Python discovery and
Rust runtime consumption. The numeric layout and runtime ABI are unchanged.
Immutable tuple publication preserves positional edges while expiring mutable
descendant contents; evaluated unbound `dict.get` uses the existing method-shape
authority rather than falling back to whole-container exposure. Unknown or rebound
callees retain the ordinary conservative analysis.

This follows the closed-world points-to approach already researched in
[findings prior art, family B](../findings_prior_art.md): availability and execution
are separate demands on the same source provenance. It introduces no source-name
exemption, import allowlist or alternative module graph. The source-record cache
schema changes with these facts, including strict decoding of selectors and class
namespace facts.

Two independent diagnosis reviews considered the reductions before implementation.
An implementation review then identified actual/default/variadic post-init
transport, builtin fallback, member reactivation, `__call__`, late namespace
publication, cleanup and factory-selection obligations. The correction addresses
those at their producers and shared worklist consumers. Regression controls use
CPython's mapping/data-descriptor and public dataclass behavior as independent
oracles, alongside cold/warm source-record graph checks. Qualification requires
the parent's 144-program census with no per-program admission additions over main,
the existing dataclass exclusion test, static landing gates and the original
hello/import-tiny instruction budget. The parent owns integration and the V1
ledger; private receipts remain in the assigned lane artifact directory.

### 12.1 Immutable membership and release custody

The publication correction retains immutable membership, not ownership of mutable
descendants. The release-custody authority remains
[lowering rules](../../spec/areas/compiler/0190_LOWERING_RULES.md): cached recursive
publication-release stability is false for an unrooted object-bearing mutable or
unknown leaf and therefore for every containing tuple/frozenset. Publication
widens release risk before rebuilding edges. Exact bytearray payloads cannot
contain Python objects and retain their independent release proof. Member
selection, joins and repeated publication must transport these facts without
inventing a retained lifetime root. Frozenset members never imply positions.

This agrees with [Python's data model](https://docs.python.org/3.12/reference/datamodel.html):
immutable containers retain their immediate referenced objects while mutable
referents can change. Erasing immutable edges is unnecessary; erasing mutable
contents at callback boundaries is mandatory. No release assertion is relaxed.

Two independent correction reviews identified consumers where publication had
been used as callback expiry. A loop could restore a mutable child's old scalar
element fact after an opaque callback inserted a finalizable object; a later
`pop()` then appeared release-safe. An earlier explicit `dict.get` argument could
similarly retain scalar key facts while a later argument installed a colliding
user key, hiding its comparison callback. The existing recursive mutable-content
expiry authority must handle loop and comprehension yields, retained temporaries,
and earlier call arguments. Ordinary binding/selection publication remains
distinct, preserving the namespace-mapping precision from section 12.
Cached iterator yields also consult the existing accumulated body-write effects:
an object write need not advance the callback epoch. The correction does not
depend on incidental unpacking or retirement callbacks to expire these facts.

The owning shape tests use CPython witnesses whose nested mutable-leaf release
runs `__del__`, and whose changed dictionary key runs `__eq__`. They retain
conservative finalizer/weakref and invocation-effect assertions, plus bytearray,
selection, repeated-publication and compact shared-DAG controls. The correction's
qualification is the whole shape suite, affected binding readers, the supplied
144-program no-gain census, the four selected native/LLVM/WASM differentials and
static gates. Earlier cost evidence and the parent-owned landing gate remain
separate facts; this correction makes no new instruction-cost claim.

## 13. Family W startup premise reconciliation (2026-11-05)

The native default finder migration now implements sections 3–4: bootstrap
publishes all default finders and hooks before user code, and the ordered
meta-path walk no longer calls `importlib_complete_initial_defaults`. Therefore
HF-737's earlier suggestion to complete Python defaults on a catalog miss is
superseded by this implementation. Keep the existing catalog-hit, catalog-miss,
pre-import observation and mutation differentials as the semantic authority.
Any remaining execution of `importlib.machinery` must be traced to an actual
consumer, not assigned the old completion cost. Family W's measurement and
runtime-init plan lives in [startup design section 10](62_startup_cold_start.md#10-runtime-startup-work-family-w-2026-11-05).

Family W recorded CPython 3.12.16 matches on native, LLVM and WASM for the
existing identity, append-first and insert-first controls. These cover a catalog
hit, miss, pre-import observation and user mutation. The enclosing matrix
exited nonzero with other failures and indeterminate guard custody; it is not
integration or release acceptance.

The static-extension catalog path has a separate existing consumer gap. The
pending-call C fixture runs its initializer, then the compiled loader reports
no compiler-emitted body. A controlled reversal of HF-749 reproduces the same
error. The private Python execution context captures CompilerNamespace
publication, while C initialization publishes exact module identity as
Extension. The parent must settle the typed C create/exec connection; a generic
cache lookup or missing-body fallback would hide that boundary. Native finder
bootstrap does not qualify this path.

## 14. The file finder is CPython's own (HF-1418, HF-297, 2026-12-24)

**End state.** Molt has no file finder of its own. `importlib.machinery.FileFinder` is the class
statement of the pinned `_bootstrap_external`, compiled. So the questions it asks the host, their
order, its loader table, its caches, its `repr` and its errors are CPython's by construction.

**Which imports it serves.** The catalog finder runs first and answers each module that is in the
image, without a file call. The file finder serves the rest: names that the build did not see, changed
paths, and direct calls.

**What refutes it.** A spec, exception or loaded module that differs from CPython's in the programs
below.

**What it replaced.** A Rust `FileFinder` that probed candidate files and never listed the directory,
tried source before extension, hashed an extension during the search and ignored `loader_details`. Its
loader classes came from a declaration that commit 6997c9ea0d left without a caller, so each hit
raised `RuntimeError: runtime support module unavailable: importlib.machinery` (HF-1058).

**Why not a repaired Rust finder.** An earlier sheet chose one, because CPython's class would run
Python for each path entry before the first import. That premise is false: `file_hook` loads the
module only when `PathFinder` asks it for an entry, which is after the catalog missed. A second
implementation of these rules also had seven differences from the first.

| Fact | One owner |
| --- | --- |
| The search, its caches, its order | The pinned `FileFinder` |
| The default loader table | The pinned `_get_supported_file_loaders` |
| Extension suffixes | `_imp.extension_suffixes()`. It is empty today, as `_imp.create_dynamic` refuses each load. HF-569 owns the list |
| Permission | The operations of `os.stat` and `os.listdir`. A refusal is an `OSError`, which the pinned code takes as an unreadable directory. The operation `importlib.filefinder.find_spec` is gone |
| The extension check | The load (`importlib_require_extension_metadata`) and the boundary check of a spec whose origin is an extension |
| Archives | `zipimport`, through `zip_hook` |

**Still open here.** `importlib_find_in_path` has one caller left, the native resources payload, which
no program is known to reach. It ends with that payload. The boundary check
finds an extension by its file name. The cost of a missed import is not measured.

**Programs.** `importlib_filefinder_custom_loader_details`, `importlib_default_finders_identity`,
`importlib_default_finders_subclass`, `import_namespace_packages` and
`import_namespace_packages_pep420`, and the two capability tests of
`tests/test_native_importlib_public_api_regressions.py`.

## 15. The loader of a compiled module (HF-1233, HF-534, HF-1407, 2026-12-29)

**Status.** Design only. No code and no Molt run. This text replaces the design of 2026-12-25 after a
critic with no context read it (sound with changes, twelve findings). "Probed" means that I ran CPython
3.12.16, 3.13.18, 3.14.10 and 3.15.2. Every statement about Molt comes from its source.

**The wrong result.** `json.__spec__.loader` is an instance of `BuiltinImporter`. CPython gives
`SourceFileLoader('json', path)`. `BuiltinImporter.find_spec('json')` returns a spec. CPython returns
None. `modulefinder`, `pyclbr`, `doctest` and `linecache` read this loader.

**The cause.** One class does two jobs. `BuiltinImporter` finds the built-in names and also the whole
compiled catalog, so its loader stands for both.

### 15.1 The rule

The finder that answers decides the loader, as in CPython. A registry row states facts. It does not
choose the finder.

| Finder | Rows that it answers | Loader that it gives |
| --- | --- | --- |
| `BuiltinImporter` | kind `RuntimeBuiltin` | the class itself |
| `FrozenImporter` | the fact `Frozen` | the class itself |
| `PathFinder` | every row that has a source file, with or without the fact `Frozen` | a new `SourceFileLoader(name, origin)` |
| `PathFinder` | kind `NamespaceParent` | `NamespaceLoader`, made by `_init_module_attrs` |
| `PathFinder` | kind `Extension` | today's extension loader, until HF-569 gives `ExtensionFileLoader` |

`Frozen` is a flag beside the kind, not a kind. `PathFinder.find_spec('os').loader` is a
`SourceFileLoader` in CPython (probed), and a program that removes `FrozenImporter` still imports `os`.
A compiled body that starts without a finder walk (`InitializingBody::spec`) gets the spec that the
default order of the finders gives.

### 15.2 The end state for each module kind

The CPython values are probed on the four versions, except the `exec_module` row, which I read. They are
equal on all four, except where a cell names a version. The compiled program gives the same values,
except where the table says "Molt".

| Module | Loader | `origin` | `has_location` | `cached` | `__file__` | `__cached__` |
| --- | --- | --- | --- | --- | --- | --- |
| Source | new `SourceFileLoader` | the path | True | the `.pyc` path | the path | the `.pyc` path to 3.14; absent on 3.15 |
| Package | the same | the path of `__init__.py` | True | the `.pyc` path | the path | as for source |
| Script `__main__` | `SourceFileLoader('__main__', file)`; `__spec__` is None | - | - | - | the path | None to 3.14; absent on 3.15 |
| Namespace | `NamespaceLoader` instance | None | False | None | None | absent |
| Built-in | the class `BuiltinImporter` | `built-in` | False | None | absent | absent |
| Frozen | the class `FrozenImporter` | `frozen` | False | None | the path | absent |
| Extension | `ExtensionFileLoader` instance. Molt: its own loader until HF-569 | the path | True | None | the path | absent |

- `__loader__ is __spec__.loader` for every kind that has a spec, `sys`, `builtins` and `_io` included.
- A path is the logical source path of the import contract, section 2.
- The extension row is `_tkinter`, the one shared library that I found in these builds. The critic found
  none.
- `loader_state` of a frozen module holds `filename` and `origname`. For `_frozen_importlib` alone,
  `filename` is None, because CPython sets `sys._stdlib_dir` after it runs `_setup`.

| Member | Source, package | Namespace | Built-in | Frozen | Extension |
| --- | --- | --- | --- | --- | --- |
| `is_package` | from the file name | True | False | from the row | False |
| `get_filename` | the path; `ImportError` for another name | absent | absent | absent | the path |
| `create_module` | None | None | the module | a new module with `__file__` | the module |
| `exec_module` | runs the file. Molt: the compiled body | does nothing | does nothing when initialized | runs the code. Molt: the compiled body | runs the init |
| `get_source` | the text of the file now | `''` | None | None | None |
| `get_source`, no file | `ImportError` from `FileNotFoundError` | - | - | - | - |
| `get_data` | the bytes of the file now; `FileNotFoundError` without it | absent | absent | absent | as for source |
| `get_code` | a code object. Molt: one fixed refusal | a code object. Molt: open, 15.10 | None | a code object. Molt: the same refusal | None |
| `get_resource_reader` | a `FileReader`; HF-383 owns its files | a `NamespaceReader` | absent | absent | a `FileReader` |

`get_source` and `get_data` read the file as it is now, not as the build read it. CPython does the same.

**`get_code` refuses in one way, whatever is on the disk.** The pinned body looks for a `.pyc`, then for
the source. So a compiled program would raise `ValueError` from `marshal`, reach `compile`, or raise
`FileNotFoundError`, by the files that the machine holds. A native `SourceLoader.get_code` calls
`self.get_filename(fullname)`, so a wrong name still gives CPython's `ImportError`. Then it refuses. It
opens no file. A subclass that defines its own `get_code` runs its own.

The two candidates for the exception:

- **`ImportError(..., name=fullname)`. I recommend it.** The rule of 2026-12-18 says that a refusal
  raises what CPython raises for its nearest refusal. `FrozenImporter.get_code('json')` raises
  `ImportError` (probed). `runpy` catches `ImportError` from `get_code` and nothing else.
- `NotImplementedError`. It is the exception of a refused `exec`. No `except ImportError` hides it. But
  it passes through `runpy` as a raw traceback (probed for `run_module`).

### 15.3 How the start stays cheap

A loader must be real from the first statement of a module, because `vars(m)`, `globals().values()` and
the C API read the dictionary directly. A value that is filled in at the first read cannot do that. The
rule was tried for class members and deleted ([regret avoided](import_native_class_binding.md)).

So `SourceLoader`, `FileLoader` and `SourceFileLoader` become native classes of the pinned module.
`_LoaderBasics` is one already, but it is `issued_early = false`; that changes. The runtime makes each
class with all its functions. A function that stays pinned runs its module at the first call.

These members get native bodies. Six are new. `exec_module` exists:

| Member | Who calls it without naming it |
| --- | --- |
| `_LoaderBasics.create_module` | every import |
| `FileLoader.__init__` | every import |
| `FileLoader.get_filename` | every import whose loader has a changed `get_filename` |
| `FileLoader.__eq__`, `__hash__` | `p.__spec__ == p.__spec__`, `x in vars(p).values()`, a set or dictionary key |
| `SourceLoader.get_code` | nobody; it is the fixed refusal |
| `_LoaderBasics.exec_module` | every import |

Discovery records a member at an attribute read. An `==` or a `hash` records nothing. A pinned `__eq__`
would run a module that the build did not link, and `==` would raise. So the two must be native.

**Reads that must go.** `external_global` loads `_bootstrap_external`. It has seven call sites:

| Site | After the change |
| --- | --- |
| `code_of_loader`, `SourceFileLoader` | reads the class from its runtime slot |
| `file_path_hook`, two reads | the image is asked first (15.5); only a directory outside the image loads the module |
| `path_finder_invalidate_caches_with`, `_NamespacePath` | adds 1 to the epoch only when the module has completed; before that, no namespace path exists |
| `path_finder_find_spec`, `compiled_namespace_spec`, `importlib_init_module_attrs_impl` | stay; only a namespace package reaches them |

A program that imports source modules and packages then runs no line of `_bootstrap_external`. A
namespace import runs it, as today.

**HF-1541 gets simpler.** The runtime makes `get_code`, `get_data` and `source_to_code`, so it records
each function when it makes the class. It records the code object when the class statement moves the
body in. `exec_module` compares both. This replaces the step after the module body that the row asks
for. The program patches the class before the pinned module runs and again after it.

### 15.4 The frozen modules

**The names.** CPython has them in three tables of `Python/frozen.c`: `bootstrap_modules`,
`stdlib_modules` and `test_modules`. All three count for `_imp.is_frozen` (probed with `__hello__`). The
set changes by release: `linecache` is frozen on 3.15 only, and `os.path` on 3.12 and 3.13 only. I
compared the pinned text and the running interpreter. `tools/gen_stdlib_module_union.py` parses that
file already (`frozen_bootstrap_sources`, `_frozen_roots`). It gives one map per release, from the full
dotted name to the original name. `tools/gen_stdlib_members.py` writes it in the stdlib manifest beside
the C modules. No hand list exists.

**The five answers of `_imp` move together.** Each one reads the rows of the image, so a frozen name
that the build did not link is not frozen here.

| Function | Today | After |
| --- | --- | --- |
| `find_frozen(name)` | None | `(None, is_package, origname)` for a frozen row, else None. `withdata=True` refuses as `get_code` does |
| `is_frozen(name)` | False | the fact |
| `is_frozen_package(name)` | False | the fact; `ImportError` for another name, as CPython |
| `get_frozen_object(name)` | `ImportError`, own text | the refusal of `get_code`; CPython's `ImportError` text for another name |
| `init_frozen(name)` | None | runs the compiled body for a frozen name, else None |

`sys._stdlib_dir` becomes `/__molt__/stdlib` in the same change. `FrozenImporter._resolve_filename`
reads it, and `_fix_up_module` asserts that its answer equals `loader_state.filename`. `site` reads it
too. `FrozenImporter.find_spec` takes `filename` from the origin of the row.
`FrozenImporter.exec_module` runs the compiled body in the module that it receives.

**The pinned `_setup` still fails after that, in three programs.** Molt calls `_setup` when a program
first needs `_frozen_importlib`, after user code. CPython calls it before any user module. Its loop runs
`FrozenImporter._fix_up_module` on each loaded module with a frozen name. I ran that function on CPython
in the state that each program leaves. It raises `AssertionError` on the four versions:

1. The program assigns `os.__file__`.
2. The program removes `FrozenImporter` and imports `runpy`, which then has a `SourceFileLoader`.
3. The program puts its own module in `sys.modules['os']`.

So `import importlib` would fail after any of them. The loop repairs modules that C code made without a
spec. Molt makes no such module, so the loop has no work. The completion row of `_frozen_importlib` in
`runtime/runtime_abi.toml` therefore stops calling `_setup`. It states the results of `_setup` as steps:
bind `sys`, `_imp`, `_thread`, `_warnings` and `_weakref`, and bind `_blocking_on` to a new
`_WeakValueDictionary()`. The two step forms are new, and discovery reads them as it reads `store`. The
source of `_setup` is identical in the four versions. Its digest joins the receipts, so a changed
`_setup` stops the generator. The loop over `sys.modules` goes away too.

### 15.5 The catalog is a path-entry finder

I compared two designs.

| Question | H: a hidden answer inside `PathFinder._get_spec` | P: a finder that the directory hook returns |
| --- | --- | --- |
| Submodule import | a compare of the row's directory with each entry of `path` | CPython's walk: importer cache, then `find_spec` of the finder |
| `pkgutil.iter_modules`, `walk_packages`, `extend_path`; `PathFinder.discover` on 3.15 | wrong: nothing on a machine without the sources, and no error | right, by CPython's own code |
| `pkg.__path__.append(d)`, a body compiled from `d` | needs a second rule | right (15.8, test 5) |
| A program that empties `sys.path_hooks` and the cache | submodules still import; CPython raises `ModuleNotFoundError` (probed) | as CPython |
| `type(sys.path_hooks[1](d))` for a directory of the image | `FileFinder`, as CPython | Molt's finder. **A difference** |
| Extra cost, one submodule import | none | 1 dictionary lookup, 1 attribute read, 1 bound method, 1 call |
| Extra cost, first import from a directory | none | 2 hook calls, 1 dropped `ImportError`, 1 finder, 1 cache entry |
| Extra cost, top-level import | none | none |

**P is the end state.** H would need P later, to repair `pkgutil`. A veteran team would regret two
mechanisms for one question. Prior art, from general knowledge and not checked here: `zipimporter` is
such a finder in CPython, and PyInstaller moved its frozen importer from `sys.meta_path` to a path-entry
finder.

**The hook.** `sys.path_hooks` keeps its two entries. `file_hook` makes the path absolute as
`FileFinder.__init__` does. It asks the registry whether the image has a file in or below that
directory. If so, it returns the image finder and makes no `stat`, so it works under a tier that refuses
`os.stat`. If not, it does what it does today.

**The image finder.** It is a native class with the attribute `path`. A program reaches it through
`sys.path_importer_cache` and `pkgutil.get_importer`.

- `find_spec(fullname, target=None)` takes the last part of the name and asks for
  `<path>/<tail>/__init__.py`, then `<path>/<tail>.py`, the order of the pinned `FileFinder`. The row
  whose name is `fullname` is tried first, so the usual case is one hash and one compare. A directory
  that only holds rows gives a spec without a loader, and `PathFinder` joins the portions.
- A `RuntimeBuiltin` row has no file here. A row that `known_import_absence` excludes is absent.
- On a miss it asks the pinned `FileFinder` of the same directory, made at the first miss. So a file
  that the program wrote after the build still gives today's error text.
- `iter_modules(prefix='')` gives the modules of the directory in CPython's order, which is by file
  name. `pkgutil` calls it because the finder has it (probed with a hook of my own). `discover` exists
  on 3.15 only.
- Both list what the binary holds, and nothing from the disk. The list is then the same on each machine.
- `invalidate_caches()` forwards to the inner `FileFinder` when one exists.

It cannot be a subclass of `FileFinder`. `pkgutil` dispatches on the class, so a subclass would get the
function that lists the disk.

**The directory index** is one sorted array of row numbers. The registry builds it at the first hook
question and keeps it to the end of the process. The rows are its only source. It moves into the image
as constant data only if the first kill line fails.

**The path decides.**

- An explicit `path` argument always decides, for a top-level name too. `PathFinder.find_spec('json',
  ['/foreign'])` is None (probed).
- The owner's exception of 2026-12-24 covers `path=None` only. `PathFinder.find_spec` then asks the
  registry for the name, without a walk, when `cls._get_spec` is the native one. A subclass with its own
  `_get_spec` gets `sys.path`, as in CPython.
- `PathFinder.find_spec('json', sys.path)` finds `json` in CPython (probed). `modulefinder` calls it
  that way. `startup_sys_path` passes no stdlib directory, so the explicit rule alone would give None.
  `/__molt__/stdlib` becomes the last entry of `sys.path`. `pkgutil.iter_modules()` then lists the
  stdlib modules too.

### 15.6 Cost

By reading, except the CPython counts. Nothing in Molt is measured.

**What CPython pays.** I counted the calls made inside importlib for one cold import, with no `.pyc`:

| Import | 3.12 to 3.14, Python calls | 3.15, Python calls | `stat` calls |
| --- | --- | --- | --- |
| Top-level source module | 86 | 82 | 3 |
| Submodule | 104 | 104 | 5 |
| Frozen module | 41 | 39 | 0 |

The pinned order is: `BuiltinImporter.find_spec`, `FrozenImporter.find_spec`, `PathFinder.find_spec`,
`_get_spec`, one cached finder for each entry, `find_spec` of that finder, the loader, the spec,
`create_module`, `_init_module_attrs`, `exec_module`.

**What one cold source import pays more than today in Molt.**

| Step | Today | After |
| --- | --- | --- |
| Finders visited, each with the import lock, a `find_spec` read and a call | 1 | 3; 2 for a frozen module |
| Inside `PathFinder`, top level | - | 1 `_get_spec` read, 1 name lookup |
| Inside `PathFinder`, submodule | - | 1 `_get_spec` read and call, 1 walk of `path`, then the P costs of 15.5 |
| Loader | shared | 1 object with the entries `name` and `path`, whose values the spec owns |
| `create_module`, `exec_module` | static functions, no bound method | 2 reads and 1 read, 3 bound methods |
| Whose code is it | nothing | 3 function compares |

For a file loader, `code_of_loader` makes 4 bound methods today, 3 to compare and 1 for `get_filename`.
The change compares the functions on the class and the entries of the instance, and makes none. For an
unchanged `get_filename` it reads `path`. By this count, a submodule import makes 7 more short-lived
bound methods and 1 loader. A frozen import makes no loader. It makes one `loader_state`.

**What a program pays that never reads `__spec__`.** The same. The loader is an entry of the module
dictionary, and 15.3 says why it cannot wait. `hello` pays once: 4 classes, 21 functions to 3.14 or 19
on 3.15, and the loader of `__main__`.

**Kill lines.** The numbers are proposals. A run must set the base first.

1. **Per import.** A program with 200 top-level modules and 20 packages of 10 modules, 420 cold imports,
   all bodies empty. The change may add at most 10 % retired instructions for each import, against its
   parent commit. P may add at most 5 % against H, measured by a build that answers inside `_get_spec`.
   The total must stay below CPython 3.15.2 on the same files with warm `.pyc` files. If 10 % fails,
   direct calls of the unchanged native finders come before landing. If 5 % fails, the index becomes
   image data.
2. **Size.** Record the module count and the binary bytes before and after, for `hello`, a program that
   prints a traceback, and the stock Django demo. `hello`: no new module and at most 1 % more bytes.
   Traceback program: at most `_frozen_importlib_external` and its own imports, and at most 2 % more
   bytes. Django: at most 1 % more bytes.

`hello` keeps its line of 1 % retired instructions. Over it, the classes become constant data of the
image. One call of the `_bootstrap_external` initializer in a program that has only source imports and
calls no pinned member also stops the change.

**Why the size can grow.** Discovery adds `*.__loader__` and `*.__spec__` to the `importer` reads of
`molt_importlib_bootstrap_external_function`. `linecache` reads both names and calls `get_source`. So a
program that reaches `traceback` links `_bootstrap_external`. Its `decode_source` needs `tokenize`,
which `linecache` imports itself on the four versions.

### 15.7 Slices, writers and deletions

| Fact | One writer |
| --- | --- |
| Kind, origin, package flag of a row | the image route, as today |
| `Frozen` flag and original name of a row | `image_program.rs`, from the stdlib manifest of the release |
| The directory index | the registry, from the rows |
| `__loader__` of a module | `_init_module_attrs` for a found module; `admit_initialization_spec` for one that the runtime makes |
| `__loader__` of a script | `publish_script_metadata` |

**Slice 1: the source loader. It needs no new row fact and can land before the Rust switch.** It holds
the native classes, the image finder and its hook, the narrow `BuiltinImporter`, the loader of
`__main__`, `__loader__`, and the stdlib entry of `sys.path`. Frozen names get `SourceFileLoader` in
this slice. That state is CPython's own under `-X frozen_modules=off` (probed: same loader, same origin,
`is_frozen` False).

It uses donor e43142a42e (`loader_donor_e43142a42e.patch`, 18 lines), which publishes `spec.loader` as
`__loader__` in `admit_initialization_spec`. Derive it again where `InitializingBody` now stores the
metadata. Do not apply the patch. The code around it has moved.

It deletes:

- `compiled_loader_singleton`, its state slot, and its uses in `compiled_module_spec`,
  `publish_script_metadata` and the tests;
- the catalog branch of `molt_importlib_compiled_loader_find_spec` and of
  `molt_importlib_importer_create_module`;
- `exec_compiled_module` with the name that it takes from the loader. The extension loader keeps its own
  methods;
- the two pinned-class reads of `file_path_hook` for a directory of the image, and the read in
  `code_of_loader`;
- the bound-method test `is_method_of`;
- in this page, the `file_hook` text of 3.2, invariant 2 of section 5 and the "catalog hit" line of
  section 7.

**Slice 2: the frozen fact. It lands with or after the switch, and only the Rust image route writes
it.** It holds the generator map, the flag, `FrozenImporter`, the five answers of `_imp`,
`sys._stdlib_dir`, the completion steps, and `co_filename` if the owner agrees. `RegistryFlag` has two
free bits (its mask is `0x3f`). `src/molt/cli/module_registry.py` gets no frozen kind.

It deletes:

- the constant answer of `molt_importlib_frozen_importer_find_spec` and the empty bodies in
  `src/molt/stdlib/_imp.py`;
- the `call = "PrivateSetup"` step and the loop that it runs;
- in this page, the `FrozenImporter` paragraph of 3.1.

Neither slice adds a line to the frozen Python front end.

### 15.8 Proof

Each program is judged by CPython 3.12 to 3.15 and runs on native and WASM. Each must be red before its
slice.

| # | Claim | Program | Red today because |
| --- | --- | --- | --- |
| 1 | The table of 15.2 for source, package, namespace and script | new `importlib_loader_of_each_kind` | the loader is a `BuiltinImporter` |
| 2 | Each finder asked for each kind, and each finder removed in turn | the same program | `BuiltinImporter` answers for `json` |
| 3 | `==`, `hash` and `in vars(p).values()` on a loader, with no `import importlib` | new `importlib_loader_equality` | the type and `hash` differ. A mutant with a pinned `__eq__` must raise |
| 4 | An explicit `path` decides; `find_spec(name, sys.path)` finds the stdlib | program 1 | the catalog ignores `path` |
| 5 | `iter_modules`, `walk_packages`, `discover` on 3.15, an edited `__path__`, an emptied hook list | new `pkgutil_compiled_package`, run where the sources are absent | the list is empty |
| 6 | `__loader__` of `sys`, `builtins`, `_io` | donor `builtin_module_specs` (`loader_donor_builtin_module_specs.py`) | `__loader__` is None |
| 7 | A patched `get_code`, `get_data` or `source_to_code`, before and after the pinned module runs | the program of HF-1541 | the compiled body runs |
| 8 | `import os, importlib`, and the three programs of 15.4 | new `importlib_frozen_modules`, slice 2 | `os.__loader__` is not `FrozenImporter`. A mutant that calls `_setup` must raise |
| 9 | The frozen names of each release | the same program, over the names that it imports | `_imp.is_frozen` is False |
| 10 | `get_code` refuses alike with no file, a source file and a `.pyc` | a native test with a declared difference from CPython | three different errors |
| 11 | No line of `_bootstrap_external` runs | a count of its initializer in the program of kill line 1 | green today; a mutant that keeps the read in `code_of_loader` must fail |

Donor program 6 waits for 34 of its 80 C modules (HF-1336). Its other imports report each failure alone.
`stdlib/importlib_meta_path_member_demand` and the turtle program of HF-1233 must stay or become green.

**Existing texts that change.**

- `tests/test_native_importlib_public_api_regressions.py`: `package-spec` and `child-spec`, from
  `BuiltinImporter` to `SourceFileLoader`.
- `tests/wasm_runtime_heavy_witnesses.py`: `spec`, the same change.
- `stdlib/importlib_default_finders_subclass`: its line `file hook` asks for the exact class
  `FileFinder` on the program's own directory. The image finder answers there. This is the difference of
  15.5. The program asks a directory without compiled files instead, if the owner accepts row 9.
- `tests/test_wasm_importlib_smoke.py` stays. It defines its own class `BuiltinImporter`.
- `compiled_loader/catalog_tests.rs` and `module_table/tests.rs` lose the singleton.

### 15.9 Owner decisions

Lines are of `docs/spec/areas/compat/contracts/import_system_contract.md`, unless the row names another
file. I change no contract. The lines are of this branch, and `lane/native-typing-ast-3` at 6bbdee4913
has the same file. On `origin/main` at 28d9b5ff19 the lines differ, and the first sentence of row 5
names `_MoltLoader` too. The sentence of row 11 is on `origin/main` and on that lane, not on this
branch. Rows 1 to 5 and 9 to 11 belong to slice 1. Rows 6 and 7, and the words on `FrozenImporter` in
row 2, belong to slice 2. Row 8 repairs text that is wrong today.

| # | Lines | Old sentence | New sentence | Reason | What breaks for a user |
| --- | --- | --- | --- | --- | --- |
| 1 | 457-459 | "`sys.path` does not decide the import of a compiled provider: `BuiltinImporter` on `sys.meta_path` serves the catalog. CPython would search `sys.path` for a source module; Molt does not." | "`sys.path` does not decide the import of a top-level compiled module: `PathFinder` on `sys.meta_path` serves it. CPython would search `sys.path`; Molt does not. An explicit `path` argument decides, as in CPython." | `BuiltinImporter` finds only built-in modules in CPython. | A program that removes `PathFinder` loses its source modules, as in CPython. |
| 2 | 274-275 | "The existing runtime-owned `BuiltinImporter` is registered before `FrozenImporter` and `PathFinder` for Molt's compiled providers." | "`BuiltinImporter` answers for built-in modules, `FrozenImporter` for frozen modules, and `PathFinder` for every module with a source file." | One class must not stand for all modules. | Code that tests for `BuiltinImporter` to detect a compiled module stops working. |
| 3 | 276-280 | "Its read-only projection uses the admitted module registry and the shared compiled loader; describing a provider does not execute or publish it." and "This is Molt's existing compiled-provider classification, not a claim that compiled source modules are CPython builtins." | "Each finder reads the admitted module registry. Describing a module does not execute or publish it." The second sentence goes. | No shared loader exists after the change. | Nothing. |
| 4 | 353-354 | "Generated metadata obtains the canonical `ModuleSpec` class and compiled-loader singleton directly from the runtime." | "Generated metadata obtains the canonical `ModuleSpec` class and the loader of the module directly from the runtime." | Each source module has its own loader. | Two modules no longer share one loader object. |
| 5 | 380-381, 393-394 | "The runtime likewise owns `BuiltinImporter`, `FrozenImporter`, `PathFinder`, `_LoaderBasics` and the shared compiled-loader singleton." and "internal loader classification, including reload's compiled-loader detection, does not change when a facade alias is rebound." | "The runtime likewise owns `BuiltinImporter`, `FrozenImporter`, `PathFinder`, `_LoaderBasics`, `SourceLoader`, `FileLoader` and `SourceFileLoader`." and "internal loader classification does not change when a facade alias is rebound." | The singleton is deleted, and three classes join. | Nothing. |
| 6 | 275-276 | "Molt has no frozen bytecode, so `FrozenImporter.find_spec` returns `None`." | "Molt has no frozen bytecode. `FrozenImporter.find_spec` describes each linked module that the pinned `Python/frozen.c` freezes, and its compiled body runs." | CPython reports these modules as frozen by default. | `os.__spec__.origin` becomes `frozen`, and `has_location` becomes False. |
| 7 | 303-304 | "`__file__`, `__spec__.origin`, a package's `__path__` and every `co_filename` report the module's logical source path." | The same sentence, then: "A built-in or frozen module has the origin `built-in` or `frozen`, as in CPython. The `co_filename` of a frozen module is `<frozen NAME>`." | CPython gives both (probed). | A traceback through `os` names `<frozen os>`, not a path. The last sentence is choice B below. |
| 8 | 207-210, 240-242, 396-397 | "The file loader classes and `_NamespacePath` stay in the machinery body, which declares them to the runtime"; "`FileFinder` is a native physical lookup leaf over its explicit directory, with no hook reentry, hidden bootstrap path injection, or module-name authorization exception."; "The frozen-external facade still requires machinery for its file, source and extension loader classes." | "The other file loader classes and `_NamespacePath` are classes of the pinned `_bootstrap_external`."; "`FileFinder` is the class of the pinned `_bootstrap_external`."; the third sentence goes. | Section 14 and the native class binding already changed this. The critic did not list these lines. | Nothing. |
| 9 | 203-204 | "`sys.path_hooks` is the archive hook followed by `FileFinder.path_hook()`" | "`sys.path_hooks` is the archive hook followed by the directory hook. For a directory that holds compiled modules, the directory hook returns the finder of the image. For another directory it returns a `FileFinder`." | `pkgutil` must see the compiled modules. The critic did not list this line. | `isinstance(finder, FileFinder)` is False for a directory of the program. Setuptools' `pkg_resources` registers on that class (from general knowledge). |
| 10 | 451 | "`sys.path` is deterministic for a given build." | The same sentence, then: "Its last entry is `/__molt__/stdlib`, the logical directory of the stdlib." | `find_spec(name, sys.path)` and `modulefinder` need the stdlib entry. | `sys.path` has one more entry, and it names no directory of the machine. |
| 11 | `dynamic_execution_policy_contract.md` 104-106 on `origin/main`; not on this branch | "`marshal.dumps` of a code object raises `ValueError`, and so does `marshal.loads` of data that holds one." | The same sentence, then: "`get_code` of a source or frozen loader raises `ImportError`, whatever files the machine holds." | The answer must not depend on a file that is left on the machine. | A tool that calls `get_code` on a compiled module gets an error, as it does today. The exception is choice A below. |

**Open choices of the owner.**

- **A. The exception of `get_code`.** `ImportError` or `NotImplementedError`. I recommend `ImportError`
  (15.2).
- **B. `co_filename` of a frozen module.** `<frozen os>` as CPython, or the logical path
  `/__molt__/stdlib/os.py`. I recommend `<frozen os>`. Tracebacks then equal CPython's, which show no
  source line there either (probed). The cost is that a user reads no path. One body has one
  `co_filename`, so a program that removes `FrozenImporter` still sees `<frozen os>`, where CPython
  gives the path.
- **C. `get_source` of a bundled module when the file is absent.** It raises `ImportError`, as CPython
  does without the file. CPython has the file, so `inspect.getsource(json)` works there. The other
  answer is to put the text of each module in the binary. I recommend `ImportError` and no text in the
  binary. The owner must accept the difference.
- **D. The type of the image finder**, row 9. I recommend it, because the other design leaves `pkgutil`
  wrong.

### 15.10 Open defects that this design leaves

**Rows that exist.**

- HF-569: `ExtensionFileLoader` and `_imp.create_dynamic`. Extension rows keep Molt's own loader until
  then.
- HF-383: the files behind `get_resource_reader` and `get_data`.
- HF-1336: 34 C modules that do not load, so donor program 6 is not complete.
- HF-1541: closes with slice 1, if the owner of the row accepts 15.3.

**Text for the integrator. The ledger has no row that names `iter_modules` or `walk_packages`.**

New row, `pkgutil` and an absent directory:

> `pkgutil.iter_modules(package.__path__)` and `pkgutil.walk_packages` give an empty list and no error
> when the sources of a compiled package are not on the machine. CPython lists the modules. By reading,
> 2026-12-29: pinned `pkgutil` asks the path-entry finder, and the default one lists the real directory.
> On 3.15, `PathFinder.discover` has the same cause. Next: the image finder of
> `docs/design/foundation/import_native_default_finders.md`, 15.5. Close with `pkgutil_compiled_package`
> on native and WASM, run where the sources are absent.

New row, modules that only a listing names:

> A program that imports the names it gets from `pkgutil.iter_modules` or `walk_packages` finds only
> modules that the build linked for another reason. The closed-world rule links nothing for a computed
> name. The image finder lists what the binary holds, so an unlinked module is missing from the list
> with no error. From general knowledge, not checked: Django finds its management commands this way.
> Next: decide whether a listing of a package whose path the build proves is a demand for its modules.
> Close with a package whose modules only a listing names.

New row, namespace `get_code`:

> `NamespaceLoader.get_code` returns a code object in CPython: the pinned body compiles the empty text.
> Contract 0216 lets `compile` only validate parsing, so a compiled program cannot give the same object
> by that call. By reading, 2026-12-29; not run. Next: run it, then use an empty body that the build
> compiled, or the refusal of `SourceLoader.get_code`.

Correction of HF-1407. Replace "CPython returns None there and finds site with the path finder." with:

> `BuiltinImporter.find_spec('site')` is None in CPython, and `FrozenImporter` finds `site`: it is in
> `stdlib_modules` of `Python/frozen.c` on 3.12 to 3.15, and `_imp.is_frozen('site')` is True (run
> 2026-12-29).

**Not checked.** Any Molt run, instruction count, size or WASM result. Windows: `_resolve_filename`
joins with `\` there, so its answer differs from a logical path with `/`; after 15.4 only a program that
calls `_fix_up_module` itself can see that. Which program roots `sys.path` holds at start. What Molt's
`compile` returns to a pinned caller.
