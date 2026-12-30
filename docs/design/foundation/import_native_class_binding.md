# Native classes in pinned stdlib modules

Status: option 1 approved, 2026-12-22. The Rust initializer binds eight classes (`BuiltinImporter`,
`FrozenImporter`, `ModuleSpec`, `PathFinder`, `_LoaderBasics`, `SourceLoader`, `FileLoader` and
`SourceFileLoader`) and both modules compile from the pinned source; the facades are gone. Rows: HF-1058, HF-1258, HF-1336, HF-559, HF-569.
It extends D8 of [the import bedrock](import_bedrock_frozen_module_layer.md) from functions
to classes and keeps IC8.

## The fact

A `class` statement in a pinned stdlib module, whose object the runtime already owns, binds
its name to that object. It creates no second class.

The runtime owns `ModuleSpec`, `BuiltinImporter`, `FrozenImporter` and `PathFinder` before any
Python body runs. `sys.meta_path` and `sys.__spec__` hold them. It also owns `_LoaderBasics`: its
`exec_module` is the one place where a file's code would start, and Molt refuses there. The three
classes under it make the loader of a compiled source file, which exists before the module has run
([15.3](import_native_default_finders.md)). The bases of a class statement are evaluated, and the class
of the runtime has the same bases. If the
pinned `_bootstrap.py` and `_bootstrap_external.py` create their own, then
`importlib.machinery.PathFinder in sys.meta_path` is False. CPython prints True.

- **Carrier.** The typed `RuntimeCallable` of the row, on the class definition. The key is the
  pinned module, the class qualname and the member receipt. The compiler resolves it once, when
  it admits the module. No later stage compares a name.
- **Writer.** `tools/gen_intrinsics.py`. The rows are in `public_objects.toml`. The receipts are in
  `config/pinned_class_receipts/<module>.json`, and `--capture-pinned-classes` writes them from the pinned
  sources. An ordinary run needs no source: it refuses when a file's pin has changed.
- **Checker.** `runtime/molt-discovery/src/pinned_class.rs`. It computes each digest again from
  the source that it compiles, so it does not trust the generator.
- **Refusal.** The compiler, when it admits the pinned file. See "Mismatch".

## Is `public_objects.toml` already the mechanism?

Half of it was. A `kind = "type"` row has the typed ID, the class factory, the name and the module.
The generator published a type only as a marker block in a file under `src/molt/stdlib`. A pinned
file has no marker, and Molt must not edit it. So the eight classes are now rows of this table with
one more field, `pinned_class`: the pinned module and the native members. No second table. The
class statement is the publication site.

Each row needs one entry that returns its class.

## The Python class body

Each member of the pinned class has one disposition in the row:

- `native`: the runtime has the body. The Python body is not compiled. The row names the
  differential that reads the member.
- `pinned`: the Python body is compiled in the pinned module. The class has the function object
  from the start. This is every function that the row does not name.

Data is neither. The docstring, the class constants, `__firstlineno__`, `__static_attributes__`
and the name, module and docstring of each function come from the receipt. The generator reads
them from the pinned source, and the runtime builds the class with them. A native body moves into
the same Python function object, so `type(vars(cls)[name])` and `__doc__` match CPython.

A class body can also store a function of its module: to 3.14 `BuiltinImporter` has
`load_module = classmethod(_load_module_shim)`. The receipt then names that function, and the
member has its name, qualified name and docstring. Such a member needs a native body.

In 3.15.2 the eight classes hold 46 functions. The runtime supplies 24 of them, and `cached` has a
setter too. 22 stay Python: `get_code`, `get_source` and `is_package` of both importers;
`_fix_up_module` and `_resolve_filename` of `FrozenImporter`; `discover` and `find_distributions` of `PathFinder`; `is_package` of `_LoaderBasics`; all of
`SourceLoader` except `get_code`; `get_data` and `get_resource_reader` of `FileLoader`; and the three
of `SourceFileLoader`. `ModuleSpec.__eq__` is native: six attribute comparisons.

No import statement needs one of the 22, so IC8 holds.

**Mismatch.** The receipt lists each statement of the class body in order: its name and the SHA-256
of its source lines, decorators included. The class header has its own digest. The compiler has the
pinned source and computes the same list. It refuses when they differ:

`importlib._bootstrap_external.PathFinder: member 'discover' is not in the native class receipt
for CPython 3.15.2`

A new pin therefore stops at the first changed member. A digest finds a changed body, not a wrong
native method. The differentials find that. The first one did.

**The native members are not correct today.** `importlib_native_class_members.py` reads all of them.
From the runtime source, `BuiltinImporter` and `FrozenImporter` differ from CPython 3.15.2 in three
ways: `create_module` and `exec_module` are instance methods, not static methods; both classes have
`load_module`, which 3.15 removed; and their base is a hidden `_MoltLoader`, not `object`. The
statement must also set `ModuleSpec.__hash__` to None, because the body defines `__eq__`. Step 3
corrects these before it binds the classes.

## Prior art

| System | What it does | Regret |
| --- | --- | --- |
| CPython | It has one class, the Python one. `init_importlib` runs the frozen body. `_setup` injects modules (`sys`, `_imp`, `_thread`, `_warnings`, `_weakref`), not types. | C needs a spec before `ModuleSpec` exists, so `bootstrap_imp` makes a stand-in with only a name (`Python/import.c:3373`). |
| PyPy | It compiles both files unchanged at interpreter level and keeps the Python classes. It puts the magic number in the namespace first. | Its source calls that injection a hack. The install step at translation time could freeze machine paths (issue 2834). |
| GraalPy | It runs the frozen pair and keeps the Python classes. Elsewhere, Java types publish through one enum, and a Python core file then runs in the same namespace. | The file can overwrite a Java-built name. I saw no check for that. |
| PEP 399 | The Python module defines the class, then imports the C one over it. | Two classes exist, and a shared test suite must find the drift. |

No system that I read binds a native class inside `_frozen_importlib`. Molt needs it only because
its import works before, and without, a Python body.

Sources: CPython 3.15.2 `Python/import.c`, `Lib/importlib/_bootstrap.py`;
[PyPy 7.0.0](https://sources.debian.org/src/pypy3/7.0.0%2Bdfsg-3/pypy/module/_frozen_importlib/__init__.py);
[GraalPy](https://raw.githubusercontent.com/oracle/graalpython/master/graalpython/com.oracle.graal.python/src/com/oracle/graal/python/builtins/Python3Core.java);
[PEP 399](https://peps.python.org/pep-0399/). I read PyPy (an old release) and GraalPy through a
page summary, not line by line.

## Options

The counts are of 2026-12-22, when `FileFinder` was the fifth class in place of `_LoaderBasics`.

| Option | Python modules | Python bodies of the five | New runtime entries | Cost |
| --- | --- | --- | --- | --- |
| 1. Bind at the class statement (proposed) | 2 | 17 | 4; the 2 payload and 2 tuple entries go | A binding in class lowering and in discovery |
| 2. Swap the name when the module publishes | 2 | 39, 22 of them dead | 1 | Code in the body sees the wrong class before the swap |
| 3. Export native types, compile no class body | 2 | 0 | 17 | Rewrites 17 pinned methods in Rust, for each Python version |
| 4. Keep the facades | 2 facades | not counted | 0 | Names stay missing; HF-1258 stays open |

Option 1 has the smallest total. Option 3 is the end state only for methods on a hot path.

## Experiment

Tree: c61's discovery tree. Program: `import importlib`. Limit: 14 GiB, on molt-linux. Run the
tree without the change, then with it.

Prediction: **370 modules, peak 11 GiB, the program builds.** The count hardly moves. Deleting the
facade removes its `globals()` call, which was the first opening in run 44. But the pinned pair
still reads `sys.modules` and calls `setattr` with computed names, and those open the graph too.
Run 44 had 372 modules, but
for the `required4` graph case with a cut facade, not for this program. The peak is a guess. If the count is below 100, D8 is also the first
discovery fix. If the peak passes 14 GiB, step 3 waits for discovery.

## Acceptance

`importlib_default_finders_identity.py` (`PathFinder in sys.meta_path`),
`importlib_module_spec.py` (`type(sys.__spec__) is ModuleSpec`) and the four module identity
checks, on native and WASM. One compile test must refuse a pinned class with a changed member.

## Decisions, 2026-12-22

1. Before the module body runs, the 17 members are absent. CPython has them. A read of a `pinned`
   member on such a class is a demand for the module. The differential is
   `sys.meta_path[2].find_distributions` in a program with no `import importlib`. It must pass
   before step 3 is done.
2. The Python front end gets no edit. The binding goes in the Rust class lowering,
   `emit_class_definition` in `runtime/molt-backend/src/source_bodies/module_initializer/class.rs`.
3. HF-1058 is its own slice after D8. `NamespaceLoader`, `NamespacePath` and the file loaders use
   the same rows.

## Where the receipts live

There is one receipt file for each pinned module, with the SHA-256 that the
stdlib manifest pins for its source. Two lanes that add classes of different
modules therefore do not edit the same file. Only
`tools/gen_intrinsics.py --capture-pinned-classes` writes the files, and
`tools/generators.py check` refuses a file that does not match the rows, the
pin or the writer's format. The files are derived state. They move to
build-time derivation together with the other generated projections.

## The frozen names

CPython runs `_frozen_importlib` and `_frozen_importlib_external` from the source of
`importlib/_bootstrap.py` and `importlib/_bootstrap_external.py`. `bootstrap_modules` and `aliases`
in the pinned `Python/frozen.c` state this. `tools/gen_stdlib_members.py` reads both tables and
writes the two rows for each release. Discovery compiles each frozen name from the pinned member,
with that member's digest and its class receipts. The two hand-written facades go.

The Python member index does not list the frozen names. The source installer writes each listed
file once.

## The calls after a module body

The body alone does not complete either module. CPython calls into both from C while it starts
(`init_importlib` and `init_importlib_external`, `Python/import.c`). Molt runs both bodies at the
first import that needs them, so the runtime makes the calls then.

`[[runtime_module_completion]]` in `runtime/runtime_abi.toml` states the steps and their order. It is
the only statement of them. A row names the pinned module. Its steps run when the body has completed,
before the import returns:

| Module | Steps |
| --- | --- |
| `_frozen_importlib` | load `_thread`, `_warnings`, `_weakref`; call `_setup(sys, _imp)`; load `_frozen_importlib_external` |
| `_frozen_importlib_external` | call `_set_bootstrap_module(_frozen_importlib)`; store itself as `_frozen_importlib._bootstrap_external` |

Either module can load first. The other one is then found in `sys.modules`, partly initialized, as in
any import cycle.

The generator makes `RuntimeRoot::completion()`: typed modules and typed names. Both readers use it.

- The runtime (`complete_runtime_module` in `module_table.rs`) executes the steps. A step that fails
  fails the import, and the module leaves `sys.modules`, as when its body fails.
- Discovery (`SourceDemands::complete`) turns the same steps into facts. `load` and each argument
  are imports. `call` is an escape of the function, with the argument modules bound to its
  parameters. `store` is a write from another module, so no reader can fold
  `_bootstrap_external = None`.

The runtime keeps the globals of each module that completes, for its own reads. CPython's
`_bootstrap` finds the suffix lists through its global `_bootstrap_external`; the native
`ModuleSpec.cached` finds them in the kept globals (`completed_globals`). A program that rebinds
`_frozen_importlib_external.SOURCE_SUFFIXES` changes both, and one that replaces the entry in
`sys.modules` changes neither. Before the module completes, no program can reach the lists. The
owner is the module table. Interpreter shutdown releases them with the module roots.

The runtime never calls `_install`. It would append the importers to `sys.meta_path` a second time.
The three `load` steps come before `_setup` because `_imp.create_builtin` in Molt returns only a
module that is already loaded.

### Other calls from the runtime into Python

These could move to a typed function root. This change does not move them.

| Runtime site | Python that it reaches | Root today |
| --- | --- | --- |
| `warnings_ext.rs:879,893` | `warnings._showwarnmsg`, `warnings.WarningMessage` | None. It reads the loaded module. |
| `warnings_ext.rs:281,298,318` | `warnings.filters`, `onceregistry`, `defaultaction` (reads, no call) | None |
| `awaitable.rs:1100` | `asyncio.futures._wait_for_future` | Whole module |
| `reduction.rs:64`, `modules.rs:1076` | `copyreg` functions, `copyreg._reconstructor` among them | Whole module |
| `email.rs:1112` | `datetime.datetime`, `datetime.timezone` | Whole module |
| `runpy.rs:124` | `importlib.util.find_spec` | Whole module |
| `tensor_runtime/objects.rs:250` | `molt.gpu.tensor.Tensor` | Whole module |
| `client_core.rs:1735` | `socketserver._lookup_server` | Whole module |
| `select.rs:141` | the poll classes of `select` | Whole module |
| `find_spec.rs:66` | `_warnings.warn` | Whole module |
| `metadata_spec.rs:593`, `path_finder.rs:152` | the loader classes of `importlib.machinery` | Whole module (HF-1058 removes both) |
| `path_finder.rs:925` | `zipimport.zipimporter` | Whole module |

"Whole module" admits the module and runs its body. It does not name the function, so discovery does
not know that the runtime calls it. I read these sites. I did not run a program for each one.

## Refusal

A statement that the Rust lowering refuses in a module with pinned classes stops the build. The
message names the module, the line, the refused construct and the first class that the module binds.

## Regret avoided: attribute reads that trigger imports

An earlier commit of this lane ran the pinned module when a read missed a member. It had three
faults. A read of `x.__doc__` on an unknown `x` added two modules to the program. `dir`, `vars`,
a computed name and `==` could raise ImportError where CPython returns a value. Each lookup path
in the runtime needed its own hook. That rule is deleted.

Now every read is complete and runs no module. Only a call needs a body.

- **Class.** The runtime creates it with its data and all its functions. A pinned function is an
  ordinary function object whose entry is `molt_importlib_bootstrap_function` or
  `molt_importlib_bootstrap_external_function`.
- **Call.** The entry runs its module and calls the function again. `__code__`, `__globals__`,
  `__builtins__`, `__closure__`, `__defaults__` and `__kwdefaults__` belong to the body, so a read
  of one also runs the module.
- **Class statement.** It moves each compiled body into the function object that the class has.
  A reference taken before the call is still the member, and a user's change to the class stays.
- **End.** The runtime holds the waiting functions in one dictionary. A class statement takes its
  own. The last one releases the dictionary.

**Discovery has no member-demand rule.** The two entries declare their module in
`runtime_abi.toml`, like `object.__reduce_ex__` declares `copyreg`. The existing rule for a runtime
entry applies: a read makes the entry a value, and a call or an escape of that value admits the
module. A receiver with a proven builtin type cannot have the functions.

**Cost.** Of 602 pinned 3.15.2 Lib files (no tests, `idlelib` or `importlib`), 7 read one of the 12
names. 79 files have a computed `getattr` (225 sites); one whose result is called or escapes admits
both modules.

**Namespaces.** `x.__dict__` and `vars(x)` produce a namespace value in the discovery flow
(`Origin::Namespace`). It follows arguments, returns and aliases as a function does. A key, a
lookup method, a view or an iteration yields the runtime entries the namespace can hold, with
`object.__reduce_ex__` among them. A proven key yields only its own entry. A read demands no
module. A call, an escape or a builtin copy (`dict(ns)`, `{**ns}`, `ns | other`) admits the module,
because the flow does not follow an element of a copy. Differential:
`importlib_namespace_function_call`.

**Cost of namespaces.** Of 606 Lib files, 36 use a namespace of an object other than `self` as a
whole (78 sites) and 9 read one by a computed key (15 sites). A pair of `items()` does not keep its
position, so the name of the pair also counts as an entry when it escapes.

**Attribute getters.** `x.__getattribute__` and `getattr` used as a value are callables that
select a member. Each is an origin, so its call yields the same runtime members, wherever the call
runs. A proven last argument of `__getattribute__` yields only its own member. The operands of the
call stay exposed: the getter does not bound what they reach. 606 Lib files call
`__getattribute__` at 9 sites and pass `getattr` as a value at 10.

## When a pinned function enters the program

A function that stays `pinned` runs its module on the first call. Discovery must know which programs
can make that call. The fact is `importer` on the entry's row in `runtime/runtime_abi.toml`: the
members, and the reads that give a program such an object (`sys.meta_path`, `sys.path_hooks`, a
module's `__spec__` or `__loader__`, `object.__subclasses__` and the `gc` listings). A call that can
select a member is held back until one of those reads is reached. A computed name on a module counts
as each source that the module has. A class that only the module's own body publishes needs no entry.

A pinned body can run again, after a program removes the module from `sys.modules`. The class stays,
and its functions stay the functions of the first module. CPython makes a new class there. Molt has one
class per importer, and the objects in `sys.meta_path` are of the first one.
