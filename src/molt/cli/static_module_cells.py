"""Static module cells: closed-world module globals (call_anatomy.md 4.5a).

Molt compiles the whole program, and spec 0216 excludes ``eval``/``exec`` and
runtime monkeypatching, so whether code can reach a module's namespace mapping
by identity is a whole-program fact. When no code can, the mapping does not
need to hold the module's globals: each global of the module's layout becomes
one fixed-address word in program data (a static cell), read and stored in
place by compiled code, with no runtime call and no dictionary mirror. The
dictionary keeps dunders and every name outside the layout; the runtime's
by-name paths (module attribute access, ``dir``, star imports, pickle's
``find_class``) consult the cells through the registry's sorted layout.

A module ``M`` is cell-eligible when every fact below holds; eligibility is
all-or-nothing per module, and an ineligible module keeps its dictionary and
slot table unchanged (``stamp_global_slots``):

C1. ``M`` has a registry row with a body and a nonempty layout, and its body
    creates its own module object (``module_new``), where the cells bind.
C2. No code reaches ``M``'s namespace mapping by identity: ``M``'s own code
    calls no ``globals()``, module-scope ``vars()``/``locals()`` or
    ``exec``/``eval`` (``PythonNamespaceSummary.own_namespace_line``), and no
    activated code anywhere reaches ``M.__dict__``, ``vars(M)``, a
    ``sys.modules`` entry's ``__dict__``, a ``__globals__`` or an
    ``f_globals`` except by literal dunder keys
    (``PythonNamespacePremise.namespace_reflected``), and no activated code
    reads a code object that ``FunctionType`` could run over another globals
    mapping (``PythonNamespacePremise.code_rebinding``), whose reads a cell
    would not see.
C3. Every writer of ``M``'s namespace is named: ``M``'s own deferred writes and
    the premise's foreign writes are known sets.
C4. ``M``'s body does not star-import (which binds names the layout lacks);
    no writer redirects ``import M`` (``ImportRedirects.redirect``: a
    ``sys.modules`` write of ``M`` or an ancestor, a hook or ``__import__``
    write), which could rebind ``M``'s identity and re-run its body over the
    same cells; and no handler can swallow a failure of ``M``'s body
    (``ImportRedirects.swallowers``: a guarded import of ``M`` or of a
    transitive importer), after which the next import re-runs the body with
    the first run's cell values (M11, HF-877).
C5. Program-wide: no extension module (the C-API can take any module's
    dictionary) and no isolate thread (``molt_thread_spawn``: the cells are
    one per process until stage 1 gives each isolate its own block).
C6. The body runs once per process: the entry module, whose body runs as
    ``__main__``, is not also imported by its own name, which would run the
    same body for a second module object over the same cells.

Each layout name of an eligible module also gets its ``InitOnce`` fact when
the module's body stores it once, unconditionally, at initialization, and no
code writes or deletes it afterward (the F1/F2 facts of
``closed_world_bindings``). A module whose value escapes (a ``sys.modules``
entry, ``importlib.import_module`` result or import name stored, returned or
passed on) may be written by any named attribute store in the program, so each
such name loses the fact; the build diagnostics name the writer site
(``escape_written``). A read of an InitOnce cell in the module's own code
that runs only after that store (``init_dominance``) is one load with no
unbound test and no retain (HF-846); every other read of an InitOnce cell keeps
the checked read, and the build diagnostics name the failed fact.

A stored Boolean can also prove a conditional publication for a local read.
The consuming path must test that same immutable Boolean, and the store must
dominate the read's execution with the true arm selected. The conditional
proof never extends to foreign imports.
"""

from __future__ import annotations

from molt.source_callable_bodies import (
    describe_namespace_write,
    SourceModuleBodyFacts,
    may_contain_operations,
    published_facts,
    published_initializer_facts,
    string_operands,
)
from molt.frontend.sema.funcmeta import (
    CALLABLE_TASK_KINDS,
    stateful_function_task_kind,
)
from molt.compiler_analysis.python_function_kind import FunctionKind

from collections.abc import Callable, Collection, Iterator, Mapping, Sequence
from dataclasses import dataclass, field
from functools import cached_property
from typing import Any, Literal

from molt._intrinsic_symbols import (
    INTRINSIC_SIGNATURES,
    INTRINSICS_WITH_ARGUMENT_BINDERS,
)
from molt._public_objects_generated import (
    PUBLIC_DIRECT_CALL_BINDINGS,
    PUBLIC_OBJECTS,
    PublicObjectKind,
)
from molt._wasm_abi_generated import (
    WASM_RUNTIME_EXPORT_BY_IMPORT,
    wasm_runtime_callable_arity,
)
from molt.builtin_callables import BUILTIN_FUNC_SPECS
from molt.typed_cache import typed_cache
from molt.compiler_analysis.builtin_binding_guards_generated import (
    BUILTIN_BINDING_GUARD_BITS,
)
from molt.compiler_analysis.python_import_redirects import ImportRedirects
from molt.cli.closed_world_bindings import (
    FUNCTION_MAKERS,
    CallablePublication,
    ModuleInitializerFacts,
    ModuleNamespaceFacts,
    InitChain,
    imported_module_of,
)
from molt.cli.chain_control import (
    ChainOp,
    UNMODELED_CONTROL,
    is_module_body_function,
    module_body_functions,
)
from molt.frontend.cfg_analysis import CFGEdgeKind, build_cfg


InitOnceKind = Literal["function", "class", "module", "intrinsic", "other"]

_VALUE_KINDS: Mapping[str, InitOnceKind] = {
    "func_new": "function",
    "func_new_closure": "function",
    "class_def": "class",
    "builtin_func": "intrinsic",
}

_DIRECT_PUBLIC_INTRINSICS = frozenset(PUBLIC_DIRECT_CALL_BINDINGS.values())


@dataclass(frozen=True)
class InitOnce:
    """A static cell its module's initialization stores exactly once, which no
    code writes or deletes afterward: once bound, it holds one object of
    ``value_kind`` for the rest of the program. ``function`` and ``index``
    locate the store op; ``line`` is its source line."""

    value_kind: InitOnceKind
    function: str = ""
    index: int = -1
    line: int | None = None
    # The value the store binds: the producer's ``out`` in ``function``. Later
    # integration steps insert ops into ``function`` (the cell bind), so the
    # producer is found by this name, never by an op index.
    value: str | None = None
    producer: Mapping[str, Any] | None = field(default=None, compare=False, repr=False)
    class_definition: str | None = None
    # Exact positional ABI or the reason that invoking the captured object
    # still needs Python's call binder.
    intrinsic_abi: tuple[str, int] | str | None = None


@dataclass(frozen=True)
class StaticCellPlan:
    """The program's cell-eligible modules and the facts on their cells."""

    modules: frozenset[str] = frozenset()
    # module -> layout name -> fact, for the names that have it.
    init_once: Mapping[str, Mapping[str, InitOnce]] = field(default_factory=dict)
    # module -> why it keeps its dictionary namespace.
    ineligible: Mapping[str, str] = field(default_factory=dict)
    # module -> builtin binding guard bits (HF-79) of the layout names some
    # code may bind: a cell store never reaches the dictionary's guard state,
    # so the bind records them when the module is created.
    guard_masks: Mapping[str, int] = field(default_factory=dict)
    # module -> (function name, op index) of each read of an InitOnce cell
    # that runs only after the cell's store (HF-846).
    init_dominated: Mapping[str, frozenset[tuple[str, int]]] = field(
        default_factory=dict
    )
    # Why each other read of an InitOnce cell keeps the checked read.
    checked_init_once_reads: tuple[str, ...] = ()
    # Each name stored once at initialization that is not InitOnce because
    # code stores it through an escaped module value, with that writer site.
    escape_written: tuple[str, ...] = ()
    # Conditional intrinsic ABI by module and name. Only a local read that
    # already carries its publication proof may use this table.
    guarded_intrinsics: Mapping[str, Mapping[str, tuple[str, int] | str]] = field(
        default_factory=dict
    )

    def diagnostics(self) -> dict[str, object]:
        return {
            "eligible": sorted(self.modules),
            "init_once": {
                module: {name: fact.value_kind for name, fact in sorted(rows.items())}
                for module, rows in sorted(self.init_once.items())
            },
            "init_dominated_reads": {
                module: len(reads)
                for module, reads in sorted(self.init_dominated.items())
            },
            "checked_init_once_reads": list(self.checked_init_once_reads),
            "escape_written": list(self.escape_written),
            "ineligible": dict(sorted(self.ineligible.items())),
        }


def _program_blocker(
    facts: Mapping[str, ModuleNamespaceFacts],
    extension_modules: Collection[str],
) -> str | None:
    if extension_modules:
        first = sorted(extension_modules)[0]
        return f"the program loads extension module {first}, whose C-API can take any module dictionary"
    for module, source in sorted(facts.items()):
        if source.isolate_spawn_line is not None:
            return (
                f"{module}:{source.isolate_spawn_line} may spawn an isolate thread, "
                "which would share the process's cells"
            )
    return None


def module_object_site(
    module: str, funcs: Sequence[Mapping[str, Any]]
) -> tuple[str, int] | None:
    """The function and op index of the ``module_new`` that creates
    ``module``'s own module object in its init, where its cells bind."""
    for func in module_body_functions(module, funcs):
        if (source := published_initializer_facts(func)) is not None:
            return func["name"], source.module_object_index
        for index, op in enumerate(func.get("ops", ())):
            if op.get("kind") == "module_new" and isinstance(op.get("out"), str):
                return func.get("name", ""), index
    return None


def _module_reason(
    module: str,
    funcs: Sequence[Mapping[str, Any]],
    facts: ModuleNamespaceFacts | None,
    import_redirects: ImportRedirects,
    importers: Collection[str],
    initializer: ModuleInitializerFacts,
) -> str | None:
    """Why ``module`` keeps its dictionary namespace (C1-C4), or None."""
    if facts is None or facts.own_names is None:
        return "its own code reflects its namespace dynamically"
    if facts.own_namespace_line is None:
        return "its source scan reported no namespace reach"
    if facts.own_namespace_line:
        return (
            f"line {facts.own_namespace_line} reaches its namespace mapping "
            "(globals(), vars(), locals(), exec or eval)"
        )
    premise = facts.premise
    if premise is None:
        return "it has no namespace premise"
    if premise.namespace_reflected:
        return (
            "some code reaches its namespace mapping by identity (__dict__, "
            "vars(), __globals__, f_globals or a sys.modules entry)"
        )
    if premise.code_rebinding:
        return (
            "some code reads a code object (__code__, f_code, gi_code, cr_code "
            "or ag_code) or loads a native extension, so FunctionType may run "
            "this module's functions over another globals mapping"
        )
    if premise.foreign_writes is None:
        return "the program writes some module namespace by a computed name" + (
            "" if premise.foreign_writer is None else f" at {premise.foreign_writer}"
        )
    if writers := import_redirects.redirect(module):
        return f"import {module} may be redirected: " + ", ".join(map(str, writers[:3]))
    if writers := import_redirects.swallowers(module, importers):
        return (
            "a handler can swallow a failure of its body, and the next import "
            "re-runs it: " + ", ".join(map(str, writers[:3]))
        )
    if initializer.open_write:
        return f"its body {describe_namespace_write(initializer.open_write)}"
    if module_object_site(module, funcs) is None:
        return "its body does not create its module object"
    return None


def _init_once_facts(
    module: str,
    facts: ModuleNamespaceFacts,
    layout: Sequence[str],
    initializer: ModuleInitializerFacts,
    escape_dropped: list[str] | None = None,
) -> dict[str, InitOnce]:
    stores, deletes = initializer.stores, initializer.deletes
    found: dict[str, InitOnce] = {}
    for name in layout:
        if name in deletes:
            continue
        reason = facts.stable_reason(name)
        if reason is not None:
            if escape_dropped is not None and facts.premise is not None:
                writer = facts.premise.escape_writer(name)
                if writer is not None and len(stores.get(name, ())) == 1:
                    escape_dropped.append(
                        f"{module}.{name} not InitOnce: written at {writer} "
                        "through an escaped module value"
                    )
            continue
        rows = stores.get(name, [])
        if len(rows) != 1 or not initializer.unconditional(rows[0]):
            continue
        store = rows[0]
        producer = initializer.producers.get((store.function, store.value or ""))
        kind = producer.get("kind") if producer is not None else None
        if producer is not None and imported_module_of(producer) is not None:
            value_kind: InitOnceKind = "module"
        else:
            value_kind = _VALUE_KINDS.get(str(kind), "other")
        intrinsic_abi = (
            _captured_intrinsic_abi(producer, initializer, store.function)
            if kind == "builtin_func" and producer is not None
            else None
        )
        found[name] = InitOnce(
            value_kind,
            store.function,
            store.index,
            store.line,
            store.value,
            producer,
            initializer.class_definition(store) if value_kind == "class" else None,
            intrinsic_abi,
        )
    return found


def plan_module_cells(
    module_functions: Mapping[str, Sequence[Mapping[str, Any]]],
    facts: Mapping[str, ModuleNamespaceFacts],
    global_layouts: Mapping[str, tuple[str, ...]],
    registered_modules: Collection[str],
    import_redirects: ImportRedirects,
    extension_modules: Collection[str] = (),
    entry_module: str | None = None,
    dep_closures: Mapping[str, Collection[str]] | None = None,
    *,
    program_functions: Sequence[Mapping[str, Any]],
    initializers: Mapping[str, ModuleInitializerFacts],
) -> tuple[StaticCellPlan, FunctionCells]:
    """Plan global and function cells from the same post-binding IR.

    Decide C1-C6 for each module with a registry row and a layout, then
    reuse one initialization proof for global reads and method loads.
    ``program_functions`` is every function of the program:
    a function runs only through a reference some op makes to its symbol."""
    candidates = sorted(
        module
        for module in registered_modules
        if global_layouts.get(module) and module in module_functions
    )
    blocker = _program_blocker(facts, extension_modules)
    if blocker is not None:
        return StaticCellPlan(
            ineligible=dict.fromkeys(candidates, blocker)
        ), FunctionCells()
    eligible: set[str] = set()
    guard_masks: dict[str, int] = {}
    init_once: dict[str, dict[str, InitOnce]] = {}
    init_dominated: dict[str, frozenset[tuple[str, int]]] = {}
    guarded_intrinsics: dict[str, dict[str, tuple[str, int] | str]] = {}
    checked: list[str] = []
    escape_written: list[str] = []
    cell_indices: dict[str, dict[str, int]] = {}
    cell_stores: dict[str, dict[str, tuple[str, str]]] = {}
    cell_reads: dict[str, dict[str, tuple[str, str]]] = {}
    late_makers: dict[str, dict[str, str]] = {}
    method_diagnostics: list[str] = []

    @typed_cache(maxsize=None)
    def references() -> dict[str, list[_Reference]]:
        symbols = {
            func.get("name", "")
            for funcs in module_functions.values()
            for func in funcs
        }
        return _symbol_references(program_functions, symbols)

    ineligible: dict[str, str] = {}
    # module -> the modules whose import runs its body first.
    importers: dict[str, set[str]] = {}
    for importer, closure in (dep_closures or {}).items():
        for dependency in closure:
            if dependency != importer:
                importers.setdefault(dependency, set()).add(importer)
    for module in candidates:
        funcs = module_functions[module]
        module_facts = facts.get(module)
        reason = _module_reason(
            module,
            funcs,
            module_facts,
            import_redirects,
            importers.get(module, ()),
            initializers[module],
        )
        if reason is None and module == entry_module and dep_closures is not None:
            importer = next(
                (
                    other
                    for other, closure in sorted(dep_closures.items())
                    if other != module and module in closure
                ),
                None,
            )
            if importer is not None:
                reason = (
                    f"{importer} imports the entry module by name, which runs "
                    "its body a second time"
                )
        if reason is not None:
            ineligible[module] = reason
            continue
        assert module_facts is not None
        eligible.add(module)
        guard_masks[module] = _written_guard_mask(module_facts, global_layouts[module])
        initializer = initializers[module]
        rows = _init_once_facts(
            module, module_facts, global_layouts[module], initializer, escape_written
        )
        execution = _ModuleExecution(module, funcs, references, initializer)
        if rows:
            init_once[module] = rows
            dominance = init_dominance(execution, rows)
            guarded_reads, intrinsic_abis = _guarded_cell_reads(
                execution,
                rows,
                initializer,
                module_facts,
                global_layouts[module],
                dominance.reads,
            )
            reads = dominance.reads | guarded_reads
            if intrinsic_abis:
                guarded_intrinsics[module] = intrinsic_abis
            if reads:
                init_dominated[module] = reads
            checked.extend(dominance.diagnostics)
        for name, callable_var, symbol, maker in _proven_method_loads(
            execution, initializer, method_diagnostics
        ):
            cells = cell_indices.setdefault(module, {})
            if symbol not in cells:
                cells[symbol] = len(global_layouts[module]) + len(cells)
                cell_stores.setdefault(maker.point[0], {})[maker.value] = (
                    module,
                    symbol,
                )
            cell_reads.setdefault(name, {})[callable_var] = (module, symbol)
        for symbol, makers in initializer.callable_publications.items():
            if len(makers) != 1 or symbol in cell_indices.get(module, {}):
                continue
            (maker,) = makers
            owner = maker.point[0]
            op = initializer.producers[(owner, maker.value)]
            if op.get("exact_method") and initializer.chain.runs_once(maker.point):
                late_makers.setdefault(owner, {})[maker.value] = module
    return StaticCellPlan(
        frozenset(eligible),
        init_once,
        ineligible,
        guard_masks,
        init_dominated,
        tuple(checked),
        tuple(escape_written),
        guarded_intrinsics,
    ), FunctionCells(
        cell_indices, cell_stores, cell_reads, tuple(method_diagnostics), late_makers
    )


def _written_guard_mask(
    facts: ModuleNamespaceFacts,
    layout: Sequence[str],
) -> int:
    """The guard bits of every layout name some code may store or delete:
    the module's own stores and deletes (module level and ``global``
    declarations) and the premise's named foreign writes."""
    written = set(facts.initializer_bindings | (facts.own_names or frozenset()))
    if facts.premise is not None and facts.premise.foreign_writes is not None:
        written |= set(facts.premise.foreign_writes)
    mask = 0
    for name in written & set(layout):
        mask |= BUILTIN_BINDING_GUARD_BITS.get(name, 0)
    return mask


# Initialization dominance (HF-846, call_anatomy.md 4.5a).

# (function name, op index, source line, op kind) of one op naming a symbol.
_Reference = tuple[str, int, int | None, str]
# A point of the init chain at which a function may start: during the op,
# or only after it completes (the op publishes the function's object).
_Entry = tuple[tuple[str, int], bool]
# Ops that name a function's code without running it.
_INERT_REFERENCES = frozenset(
    {
        "code_slot_set",
        "namespace_code_compiled",
        "function_init_compiled",
        "trace_enter_slot",
    }
)
# Ops that name a function and also hold its object as an operand: a guarded
# or keyword call (the callee word) and a generator frame allocation (the
# function).
_OBJECT_MEDIATED = frozenset({"call_guarded", "call_keywords", "alloc_task"})
# The call that records a new function object's metadata; it runs nothing.
_FUNCTION_METADATA = "molt_function_init_metadata_packed"
# Stores that publish a value into a module namespace without running it.
_PUBLICATIONS = frozenset({"module_set_attr", "dict_set"})
# An attribute store into the new function object itself (its
# ``__annotations__``, ``__annotate__`` or ``__type_params__``): the function
# type has no user ``__setattr__``, the fresh object holds no earlier value
# whose finalizer could run, and the store makes the stored value reachable
# from the function, not the function from anywhere else.
_RECEIVER_STORES = frozenset({"set_attr_generic_obj"})


def _symbol_references(
    program_functions: Sequence[Mapping[str, Any]],
    symbols: Collection[str],
) -> dict[str, list[_Reference]]:
    """Every op that names one of the queried function symbols in ``s_value``:
    the ``func_new`` that creates a function's object, a direct call, and any
    other op that names it. A function runs only through such a reference."""
    found: dict[str, list[_Reference]] = {}
    for func in program_functions:
        name = func.get("name", "")
        for index, kind, line, symbol in string_operands(func):
            if symbol in symbols:
                found.setdefault(symbol, []).append((name, index, line, kind))
    return found


def _maker_entries(
    ops: Sequence[Mapping[str, Any]], function: str, makers: set[int]
) -> dict[int, tuple[_Entry, ...]]:
    """Index where any of this initializer's function objects can first run."""
    uses: dict[str, list[_Entry]] = {
        out: [] for index in makers if isinstance(out := ops[index].get("out"), str)
    }
    for index, op in enumerate(ops):
        args = op.get("args") or ()
        kind = op.get("kind")
        if kind == "function_init_compiled" or (
            kind == "call" and op.get("s_value") == _FUNCTION_METADATA
        ):
            continue
        for arg in args:
            if not isinstance(arg, str) or (entries := uses.get(arg)) is None:
                continue
            if (
                kind in _RECEIVER_STORES
                and len(args) == 2
                and args[0] == arg
                and args[1] != arg
            ):
                continue
            publication = (
                kind in _PUBLICATIONS
                and len(args) == 3
                and args[2] == arg
                and arg not in args[:2]
            )
            entry = ((function, index), publication)
            if not entries or entries[-1] != entry:
                entries.append(entry)
    return {
        maker: tuple(
            entry
            for entry in uses.get(ops[maker].get("out"), ())
            if entry[0][1] > maker
        )
        for maker in makers
    }


def _function_entries(
    module: str,
    funcs: Sequence[Mapping[str, Any]],
    chain: InitChain,
    body: frozenset[str],
    references: Mapping[str, Sequence[_Reference]],
) -> dict[str, tuple[frozenset[_Entry] | None, str]]:
    """For each of ``module``'s functions, the init-chain points at which it
    may start, or None when it may start at any time, with the reference
    that decides it. A reference in the init chain starts it at that op (a
    ``func_new`` through its object's uses); one inside another of the
    module's functions starts it no earlier than that function; a reference
    that runs many times is one start point, dominated or not as a whole. A
    function with no reference may start at any time, and so may one named by
    code outside the chain (another module, a chunk that may run twice),
    except through an op that holds the function's object
    (``_OBJECT_MEDIATED``): that object exists once its ``func_new`` in the
    chain has run and is published (the program reads no code object,
    ``code_rebinding``), so such a reference adds no start point before the
    object's own entries. A call by symbol alone (``call``,
    ``call_internal``) holds no object and may run first, as in an import
    cycle. The least fixed point admits recursion: a function that only names
    itself adds no entry."""
    candidates = sorted(
        func.get("name", "") for func in funcs if func.get("name", "") not in body
    )
    entries: dict[str, tuple[frozenset[_Entry] | None, str]] = {
        name: (
            (frozenset(), "")
            if references.get(name)
            else (None, f"{name} has no static reference")
        )
        for name in candidates
    }
    # One operand index serves every maker in an initializer and every
    # iteration of the entry fixed point.
    created_in_chain: set[str] = set()
    makers: dict[str, set[int]] = {}
    for name in candidates:
        for user, index, _line, kind in references.get(name, ()):
            if user in chain.functions and kind in FUNCTION_MAKERS:
                created_in_chain.add(name)
                makers.setdefault(user, set()).add(index)
    maker_entries = {
        user: _maker_entries(chain.functions[user].ops, user, sites)
        for user, sites in makers.items()
    }
    changed = True
    while changed:
        changed = False
        for name in candidates:
            current, _witness = entries[name]
            if current is None:
                continue
            found: set[_Entry] = set(current)
            verdict: tuple[frozenset[_Entry] | None, str] | None = None
            for user, index, line, kind in references.get(name, ()):
                if user == name:
                    continue
                if user in chain.functions:
                    if kind in _INERT_REFERENCES:
                        continue
                    if kind in FUNCTION_MAKERS:
                        found.update(maker_entries[user][index])
                    else:
                        found.add(((user, index), False))
                elif name in created_in_chain and (kind in _OBJECT_MEDIATED):
                    # This op holds the function's object, which exists only
                    # after the chain published it: already an entry.
                    continue
                elif user in entries:
                    starts = entries[user][0]
                    if starts is None:
                        verdict = (None, f"{user} names it at line {line}")
                        break
                    found.update(starts)
                else:
                    verdict = (None, f"{user} names it at line {line}")
                    break
            if verdict is None and found != current:
                verdict = (frozenset(found), "")
            if verdict is not None:
                entries[name] = verdict
                changed = True
    return entries


@dataclass(frozen=True)
class _ModuleExecution:
    module: str
    functions: Sequence[Mapping[str, Any]]
    references: Callable[[], Mapping[str, Sequence[_Reference]]]
    initializer: ModuleInitializerFacts

    @property
    def chain(self) -> InitChain:
        return self.initializer.chain

    @cached_property
    def body(self) -> frozenset[str]:
        return frozenset(
            name
            for func in self.initializer.body
            if isinstance(name := func.get("name", ""), str)
        )

    @cached_property
    def entries(self) -> dict[str, tuple[frozenset[_Entry] | None, str]]:
        return _function_entries(
            self.module, self.functions, self.chain, self.body, self.references()
        )


@dataclass(frozen=True)
class InitDominance:
    """Which reads of a module's InitOnce cells run only after their store."""

    # (function name, op index) of each dominated read.
    reads: frozenset[tuple[str, int]] = frozenset()
    # Why each other read of an InitOnce cell keeps the checked read.
    diagnostics: tuple[str, ...] = ()


def init_dominance(
    execution: _ModuleExecution,
    init_once: Mapping[str, InitOnce],
) -> InitDominance:
    """Decide, for each read of an InitOnce cell of ``module`` in its own
    code, whether it runs only after the cell's one store: in the init chain,
    the store dominates the read (``InitChain``); in one of the module's
    functions, the store dominates every point at which the function may
    start. The rule never crosses into another module, so an import cycle
    cannot run a read early."""
    from molt.cli.frontend_integration import _global_name_sites

    reads = [
        function
        for function in execution.functions
        if (facts := published_facts(function)) is None
        or (
            "module_get_global" in facts.kinds
            and any(
                kind == "const_str" and name in init_once
                for _, kind, _, name in facts.string_operands
            )
        )
    ]
    if not reads:
        return InitDominance()
    module = execution.module
    chain, entries, body = execution.chain, execution.entries, execution.body
    dominated: set[tuple[str, int]] = set()
    diagnostics: list[str] = []
    for func in reads:
        name = func.get("name", "")
        for index, op, global_name in _global_name_sites(func):
            fact = init_once.get(global_name)
            if fact is None or op.get("kind") != "module_get_global":
                continue
            store = (fact.function, fact.index)
            if name in body:
                if chain.dominates(store, (name, index)):
                    dominated.add((name, index))
                    continue
                reason = (
                    f"the store at line {fact.line} does not run before it on every path"
                    if name in chain.functions
                    else f"{name} is a body chunk outside the run-once chain"
                )
            else:
                starts, witness = entries.get(
                    name, (None, f"{name} is not a function of {module}")
                )
                if starts is not None and all(
                    chain.dominates(store, point) and (after or point != store)
                    for point, after in starts
                ):
                    dominated.add((name, index))
                    continue
                if starts is not None:
                    point = next(
                        point
                        for point, after in starts
                        if not (
                            chain.dominates(store, point) and (after or point != store)
                        )
                    )
                    line = chain.functions[point[0]].ops[point[1]].get("source_line")
                    witness = f"it may start at {point[0]} line {line}"
                reason = (
                    f"{name} may run before the store at line {fact.line}: {witness}"
                )
            diagnostics.append(
                f"{module}:{op.get('source_line')} {global_name}: checked read: {reason}"
            )
    return InitDominance(frozenset(dominated), tuple(diagnostics))


def _guarded_cell_reads(
    execution: _ModuleExecution,
    rows: Mapping[str, InitOnce],
    initializer: ModuleInitializerFacts,
    facts: ModuleNamespaceFacts,
    layout: Sequence[str],
    dominated: frozenset[tuple[str, int]],
) -> tuple[frozenset[tuple[str, int]], dict[str, tuple[str, int] | str]]:
    """Prove a conditional store under the same immutable Boolean at a read.

    Reuse initialization and entry dominance on the CFG conditioned on the
    true arm. Each admissible predicate is an actual Boolean producer, so
    evaluating the same cell again cannot execute a different truth protocol.
    This is a read-side proof. Conditional cells do not enter `init_once`,
    which other consumers use across foreign imports without this guard.
    """
    from molt.cli.frontend_integration import _global_name_sites
    from molt.frontend.cfg_analysis import build_cfg

    boolean_values = {
        (row.function, row.value): name
        for name, row in rows.items()
        if row.producer is not None
        and row.producer.get("kind") in {"bool", "not", "const_bool"}
    }
    if not boolean_values:
        return frozenset(), {}
    possible = {
        name: writes[0]
        for name in layout
        if name not in rows
        and name not in initializer.deletes
        and len(writes := initializer.stores.get(name, ())) == 1
        and facts.stable_reason(name) is None
    }
    if not possible:
        return frozenset(), {}

    def tested_values(
        condition: Mapping[str, Any], defs: Mapping[str, Mapping[str, Any]]
    ) -> tuple[str, ...]:
        args = condition.get("args") or ()
        if len(args) != 1:
            return ()
        (name,) = args
        value = defs.get(name, {})
        operands = value.get("args") or ()
        if value.get("kind") == "bool" and len(operands) == 1:
            return name, operands[0]
        return (name,)

    chain = execution.chain
    branches: dict[str, list[tuple[int, int, str]]] = {}
    for function, body in chain.functions.items():
        defs = {op["out"]: op for op in body.ops if "out" in op}
        for at, end in body.graph.if_to_end.items():
            if at in body.graph.if_to_else:
                continue
            name = next(
                (
                    boolean_values[function, value]
                    for value in tested_values(body.ops[at], defs)
                    if (function, value) in boolean_values
                ),
                None,
            )
            if name is not None and chain.dominates(
                (rows[name].function, rows[name].index), (function, at)
            ):
                branches.setdefault(function, []).append((at, end, name))
    if not branches:
        return frozenset(), {}

    conditioned: dict[tuple[str, int, int], InitChain] = {}
    stores: dict[str, tuple[str, tuple[str, int], InitChain]] = {}
    for name, write in possible.items():
        body = chain.functions.get(write.function)
        if body is None or write.function not in branches:
            continue
        store = (write.function, write.index)
        if not chain.runs_once(store):
            continue
        for at, end, guard in branches.get(write.function, ()):
            if not at < store[1] < end:
                continue
            key = (write.function, at, end)
            if key not in conditioned:
                true_arm = list(body.ops)
                true_arm[at] = true_arm[end] = {"kind": "nop"}
                conditioned[key] = InitChain(
                    execution.module,
                    [
                        {**func, "ops": true_arm}
                        if func.get("name") == write.function
                        else func
                        for func in execution.initializer.body
                    ],
                )
            stores[name] = (guard, store, conditioned[key])
            break
    if not stores:
        return frozenset(), {}

    proven: set[tuple[str, int]] = set()
    intrinsic_abis: dict[str, tuple[str, int] | str] = {}
    for func in execution.functions:
        function = func.get("name", "")
        if not may_contain_operations(func, {"module_get_global"}):
            continue
        ops = func.get("ops", ())
        if not any(op.get("kind") == "if" for op in ops) or any(
            op.get("kind") in UNMODELED_CONTROL for op in ops
        ):
            continue
        reads = {
            op["out"]: (name, index)
            for index, op, name in _global_name_sites(func)
            if op.get("kind") == "module_get_global" and "out" in op
        }
        candidates = [(name, index) for name, index in reads.values() if name in stores]
        if not candidates:
            continue
        defs = {op["out"]: op for op in ops if "out" in op}
        cfg = build_cfg([ChainOp(op) for op in ops])
        true_arms: dict[str, list[int]] = {}
        for at in cfg.control.if_to_end:
            read = next(
                (
                    reads[value]
                    for value in tested_values(ops[at], defs)
                    if value in reads
                ),
                None,
            )
            if read is None or (function, read[1]) not in dominated:
                continue
            branch, arm = cfg.block_for_op(at), cfg.block_for_op(at + 1)
            if (
                arm is not None
                and branch is not None
                and len(cfg.successors.get(branch, ())) == 2
                and cfg.predecessors.get(arm) == (branch,)
            ):
                true_arms.setdefault(read[0], []).append(arm)
        for name, index in candidates:
            guard, store, assumed = stores[name]
            block = cfg.block_for_op(index)
            if block is None or not any(
                cfg.dominance.dominates(arm, block) for arm in true_arms.get(guard, ())
            ):
                continue
            if function in execution.body:
                ready = assumed.dominates(store, (function, index))
            else:
                starts, _ = execution.entries.get(function, (None, ""))
                ready = starts is not None and all(
                    assumed.dominates(store, point) and (after or point != store)
                    for point, after in starts
                )
            if ready:
                proven.add((function, index))
                if name not in intrinsic_abis:
                    write = possible[name]
                    producer = initializer.producers.get(
                        (write.function, write.value or ""), {}
                    )
                    if producer.get("kind") == "builtin_func":
                        intrinsic_abis[name] = _captured_intrinsic_abi(
                            producer, initializer, write.function
                        )
    return frozenset(proven), intrinsic_abis


# Proven direct calls (HF-846 slice 2).

# The frontend's fact on a ``func_new`` of a synchronous def with positional
# parameters only (``OpIR::direct_shape``).
DIRECT_SHAPE_FIELD = "direct_shape"


def _proven_call_reason(
    call: Mapping[str, Any],
    producer: Mapping[str, Any] | None,
    callee_entry: Mapping[str, Any] | None,
) -> str | None:
    """Why a guarded or keyword call whose callee is a dominated read of an
    ``InitOnce(function)`` cell is not a proven call of its target, or None.

    The cell holds the object its one ``func_new`` created; the program
    reaches no code object (``code_rebinding``), so no code replaces that
    object's code. An exact positional call of a positional-only, synchronous
    def binds nothing, so ``__defaults__`` and ``__kwdefaults__`` cannot
    change it either. A keyword call proves only its callee's identity: TIR
    binds its arguments against the callee's signature, or the call takes
    the runtime's vector entry (HF-670). The entry adopts its arguments
    exactly when the call instruction does, which is the shape the admission
    call would check."""
    target = call.get("s_value")
    keyword_call = call.get("kind") == "call_keywords"
    if producer is None or producer.get("kind") != "func_new":
        return "the cell's store is not a func_new without a closure"
    if producer.get("task_kind") is not None:
        return "the cell holds a stateful task factory"
    if producer.get("s_value") != target:
        return f"the cell holds {producer.get('s_value')}, not {target}"
    supplied = len(call.get("args") or ()) - 1
    if not keyword_call and producer.get(DIRECT_SHAPE_FIELD) is not True:
        return f"{target} has a parameter shape that needs binding"
    if not keyword_call and producer.get("value") != supplied:
        return f"the call passes {supplied} of {producer.get('value')} parameters"
    if callee_entry is None:
        return f"{target} has no function record"
    parameters = callee_entry.get("parameter_custody") or ()
    arguments = (call.get("argument_custody") or ())[1:]
    # Source calls transfer every supplied argument, while synthesized calls
    # borrow them all. Keyword binding may permute arguments or construct
    # collection parameters, so every bound entry slot must agree.
    if keyword_call:
        expected = arguments[0] if arguments else "borrowed"
        mismatch = any(item != expected for item in (parameters or ("borrowed",)))
    else:
        mismatch = tuple(parameters or ("borrowed",) * supplied) != tuple(
            arguments or ("borrowed",) * supplied
        )
    if mismatch:
        return f"{target}'s entry custody differs from the call's"
    return None


def _init_once_views(
    functions: list[dict[str, Any]],
    module_functions: Mapping[str, list[dict[str, Any]]],
) -> tuple[dict[str, int], dict[str, dict[str, dict[str, Any]]]]:
    """Each function's position in ``functions`` and, per module, its current
    body. Earlier integration steps replace function dicts copy-on-write in
    ``functions`` only (the global slot stamps), so a body is found by name
    there first."""
    position = {
        function.get("name", ""): index for index, function in enumerate(functions)
    }
    views = {
        module: {
            func.get("name", ""): functions[position[func.get("name", "")]]
            if func.get("name", "") in position
            else func
            for func in module_funcs
        }
        for module, module_funcs in module_functions.items()
    }
    return position, views


def _init_once_reads(ops: Sequence[Mapping[str, Any]]) -> dict[str, tuple[str, str]]:
    """``out`` -> (the module whose cell it reads, the global's name) for each
    ``init_once`` stamp in ``ops``: a module's own init-dominated reads
    (``stamp_global_slots``) and proven foreign reads of another module's cell
    (``stamp_foreign_globals``, HF-845)."""
    constants = {
        op.get("out"): op.get("s_value") for op in ops if op.get("kind") == "const_str"
    }
    reads: dict[str, tuple[str, str]] = {}
    for op in ops:
        slot = op.get("global_slot")
        args = op.get("args") or ()
        out = op.get("out")
        name = constants.get(args[1]) if len(args) > 1 else None
        if (
            op.get("kind") == "module_get_global"
            and isinstance(slot, Mapping)
            and slot.get("cell") is True
            and slot.get("init_once") is True
            and isinstance(out, str)
            and isinstance(name, str)
        ):
            reads[out] = (str(slot.get("module")), name)
    return reads


def _write_back(
    functions: list[dict[str, Any]],
    module_functions: Mapping[str, list[dict[str, Any]]],
    position: Mapping[str, int],
    rewritten: Mapping[str, dict[str, Any]],
) -> None:
    """Publish rewritten bodies to both views."""
    for name, function in rewritten.items():
        if name in position:
            functions[position[name]] = function
    for module_funcs in module_functions.values():
        for index, func in enumerate(module_funcs):
            name = func.get("name", "")
            if name in position:
                module_funcs[index] = functions[position[name]]


def _task_constructor(
    call: Mapping[str, Any],
    producer: Mapping[str, Any] | None,
    has_record: Callable[[str], bool],
    following: Mapping[str, Any],
    tuple_name: Callable[[], str],
) -> list[dict[str, Any]] | str | None:
    """Allocate an admitted state's frame at an exact positional call.

    An InitOnce function read names the same constructor the binder would
    call. The argument slots, poll body and Python context all come from the
    function's defining operation. Allocate its task without binding again.
    A final vararg slot takes one tuple of the surplus arguments. Omitted
    fixed parameters still use the ordinary defaults binder.

    Return the replacement ops, a binder diagnostic, or None for a regular
    function.
    """
    if producer is None or producer.get("kind") != "func_new":
        return None
    task_kind = producer.get("task_kind")
    if not isinstance(task_kind, str) or task_kind not in CALLABLE_TASK_KINDS:
        return None
    poll = producer.get("s_value")
    if not isinstance(poll, str) or not has_record(poll):
        return f"{poll} has no function record"
    args = list(call.get("args") or ())
    supplied = len(args) - 1
    packing: list[dict[str, object]] = []
    slot = producer.get("task_vararg_slot")
    if slot is not None:
        if (
            type(slot) is not int
            or slot < 0
            or producer.get("value") != slot + 1
            or producer.get(DIRECT_SHAPE_FIELD)
        ):
            return f"{poll} has an invalid vararg slot"
        if supplied < slot:
            return f"the call omits fixed parameters of {poll}"
        if (
            following.get("kind") != "check_exception"
            or following.get("exception_edge") != "origin"
        ):
            return f"{poll} has no checked edge for vararg packing"
        name = tuple_name()
        location = {
            key: call[key]
            for key in ("source_line", "col_offset", "end_col_offset")
            if key in call
        }
        packing = [
            {
                "kind": "tuple_new",
                "args": args[1 + slot :],
                "out": name,
                "type_hint": "tuple",
                **location,
            },
            dict(following),
        ]
        args = [*args[: 1 + slot], name]
    elif producer.get(DIRECT_SHAPE_FIELD) is not True:
        return f"{poll} has a parameter shape that needs binding"
    elif producer.get("value") != supplied:
        return f"the call passes {supplied} of {producer.get('value')} parameters"
    frame_bytes = producer.get("task_closure_size")
    if not isinstance(frame_bytes, int) or isinstance(frame_bytes, bool):
        return f"{poll} has no frame size"
    task = {key: value for key, value in call.items() if key != "argument_custody"}
    task.update(
        kind="alloc_task",
        s_value=poll,
        value=frame_bytes,
        task_kind=task_kind,
        # alloc_task_operands: the function, then the payload words.
        args=args,
    )
    return [*packing, task]


def _checked_coroutine_await_alias(
    ops: Sequence[dict[str, Any]],
    call_index: int,
    allocation: Mapping[str, Any],
) -> tuple[int, dict[str, Any]] | None:
    """Keep the checked task identity through native await acquisition.

    Allocation can return a failure sentinel. The normal successor of its
    Origin check has passed that failure, with only a location update before
    acquisition. No label or intervening operation can join another path.
    A native coroutine's acquisition just retains it; the owned alias leaves
    the same lifetime and keeps the await's poll and exception edges.
    """
    if allocation.get("task_kind") != stateful_function_task_kind(FunctionKind.ASYNC):
        return None
    result = allocation.get("out")
    if not isinstance(result, str) or result == "none":
        return None
    check_index = call_index + 1
    if check_index >= len(ops):
        return None
    check = ops[check_index]
    if (
        check.get("kind") != "check_exception"
        or check.get("exception_edge") != "origin"
    ):
        return None
    index = check_index + 1
    if index < len(ops) and ops[index].get("kind") == "frame_set_location":
        index += 1
    if index >= len(ops):
        return None
    acquire = ops[index]
    if (
        acquire.get("kind") != "call"
        or acquire.get("s_value") != WASM_RUNTIME_EXPORT_BY_IMPORT["get_awaitable"]
        or acquire.get("args") != [result]
        or acquire.get("argument_custody")
    ):
        return None
    alias = {key: value for key, value in acquire.items() if key != "s_value"}
    alias["kind"] = "binding_alias"
    return index, alias


def _captured_intrinsic_abi(
    producer: Mapping[str, Any], initializer: ModuleInitializerFacts, function: str
) -> tuple[str, int] | str:
    """Resolve the executable declaration and its Python positional ABI."""
    symbol = producer.get("s_value")
    arity = producer.get("value")
    if not isinstance(symbol, str) or type(arity) is not int:
        return "the cell's builtin_func has no symbol and arity"
    if wasm_runtime_callable_arity(symbol) != arity:
        return "the cell's builtin_func does not match a runtime callable ABI"
    names = producer.get("args") or ()
    if len(names) != 1 or not isinstance(names[0], str):
        return "the cell's builtin_func has no proven intrinsic name operand"
    operand = initializer.producers.get((function, names[0]))
    if (
        operand is None
        or operand.get("kind") != "const_str"
        or not isinstance(declaration := operand.get("s_value"), str)
    ):
        return "the cell's builtin_func name operand is not a literal"
    # The runtime can acquire a replacement from the current builtins
    # namespace for these spellings. The builtin_name metadata is not read
    # by the constructor.
    if declaration in BUILTIN_FUNC_SPECS:
        return f"the name operand {declaration!r} reads the active builtins namespace"
    if declaration.startswith("_molt_") and declaration not in INTRINSIC_SIGNATURES:
        declaration = declaration[1:]
    if INTRINSIC_SIGNATURES.get(declaration) != (symbol, arity):
        return "the name operand does not select the declared intrinsic and arity"
    if declaration in INTRINSICS_WITH_ARGUMENT_BINDERS:
        return "the intrinsic uses a native Python argument binder"
    public = PUBLIC_OBJECTS.get(declaration)
    if (
        public is not None
        and public.kind is PublicObjectKind.BUILTIN_FUNCTION_OR_METHOD
        and declaration not in _DIRECT_PUBLIC_INTRINSICS
    ):
        return "the intrinsic's Python binder does not admit a direct full-arity call"
    return symbol, arity


def _intrinsic_call(
    call: Mapping[str, Any], abi: tuple[str, int] | str
) -> dict[str, Any] | str:
    """Call an InitOnce intrinsic's proven ABI with its full positional arity."""
    if isinstance(abi, str):
        return abi
    symbol, arity = abi
    args = list(call.get("args") or ())
    supplied = len(args) - 1
    if supplied != arity:
        return f"the call passes {supplied} of {arity} parameters"
    direct = {
        key: value
        for key, value in call.items()
        if key in {"out", "type_hint", "source_line", "col_offset", "end_col_offset"}
    }
    direct.update(kind="call", s_value=symbol, args=args[1:])
    return direct


def _guarded_intrinsic_call(
    original: dict[str, Any],
    direct: dict[str, Any],
    temporary: Callable[[str], str],
) -> list[dict[str, Any]]:
    """Keep ordinary CALL if shutdown has cleared the captured cell to None."""
    none = temporary("retired_cell_none")
    retired = temporary("retired_cell_test")
    merge: list[dict[str, object]] = []
    if isinstance(result := original.get("out"), str) and result != "none":
        cold_result = temporary("retired_cell_cold_result")
        hot_result = temporary("retired_cell_hot_result")
        original = {**original, "out": cold_result}
        direct = {**direct, "out": hot_result}
        merge.append({"kind": "phi", "args": [cold_result, hot_result], "out": result})
    return [
        {"kind": "const_none", "out": none},
        {"kind": "is", "args": [original["args"][0], none], "out": retired},
        {"kind": "if", "args": [retired], "type_hint": "bool"},
        original,
        {"kind": "else"},
        direct,
        {"kind": "end_if"},
        *merge,
    ]


def _imported_cell(
    module: str,
    row: InitOnce,
    initializers: Mapping[str, ModuleInitializerFacts],
    namespaces: Mapping[str, ModuleNamespaceFacts],
    dependencies: Mapping[str, Collection[str]],
    on_demand: frozenset[str],
) -> tuple[str, str] | None:
    """The source cell of a completed, canonical from-import into this cell."""
    op = row.producer
    if op is None or op.get("kind") != "module_import_from":
        return None
    args = op.get("args") or ()
    body = initializers.get(module)
    namespace = namespaces.get(module)
    if len(args) != 2 or body is None or namespace is None or namespace.premise is None:
        return None
    provider = body.import_results.get((row.function, args[0]))
    name = body.producers.get((row.function, args[1]), {})
    if (
        provider is None
        or provider not in dependencies.get(module, ())
        or module in dependencies.get(provider, (module,))
        or module in on_demand
        or provider in namespace.premise.noncanonical_imports
        or name.get("kind") != "const_str"
        or not isinstance(member := name.get("s_value"), str)
    ):
        return None
    # Only an ordinary module's lookup reads its stored binding directly.
    provider_namespace = namespaces.get(provider)
    provider_init = initializers.get(provider)
    if (
        provider_namespace is None
        or provider_init is None
        or provider_namespace.stable_reason("__class__") is not None
        or "__class__" in provider_init.stores
    ):
        return None
    return provider, member


def _local_keyword_producers(
    ops: Sequence[Mapping[str, Any]], parameters: Collection[str]
) -> dict[int, int]:
    """Map each admitted module-body keyword call to its FuncNew index.

    The successful continuation of the creation's exception check must
    dominate the call. A definition's block alone also precedes its failure.
    """
    calls = [
        (index, args[0])
        for index, op in enumerate(ops)
        if op.get("kind") == "call_keywords"
        and not op.get("proven_target")
        and (args := op.get("args"))
    ]
    if not calls:
        return {}
    targets = {target for _, target in calls}
    definitions: dict[str, int] = {}
    ambiguous = targets.intersection(parameters)
    for index, op in enumerate(ops):
        name = op.get("out")
        if isinstance(name, str) and name in targets:
            if name in definitions:
                ambiguous.add(name)
            definitions[name] = index
        variable = op.get("var")
        if variable in targets:
            ambiguous.add(variable)
    creations = {
        index: definition
        for index, target in calls
        if target not in ambiguous
        and (definition := definitions.get(target)) is not None
        and ops[definition].get("kind") == "func_new"
    }
    if not creations or any(op.get("kind") in UNMODELED_CONTROL for op in ops):
        return {}

    cfg = build_cfg([ChainOp(op) for op in ops])
    proven: dict[int, int] = {}
    for index, definition in creations.items():
        creation = cfg.block_for_op(definition)
        call = cfg.block_for_op(index)
        if creation is None or call is None:
            continue
        check = creation + 1
        success = check + 1
        if (
            cfg.successors.get(creation) == (check,)
            and ops[cfg.blocks[check].start].get("kind") == "check_exception"
            and cfg.predecessors.get(check) == (creation,)
            and cfg.edge_kinds.get((check, success)) == CFGEdgeKind.NORMAL
            and cfg.predecessors.get(success) == (check,)
            and cfg.dominance.dominates(success, call)
        ):
            proven[index] = definition
    return proven


def prove_resolved_calls(
    functions: list[dict[str, Any]],
    module_functions: Mapping[str, list[dict[str, Any]]],
    plan: StaticCellPlan,
    *,
    initializers: Mapping[str, ModuleInitializerFacts] | None = None,
    namespaces: Mapping[str, ModuleNamespaceFacts] | None = None,
    dependencies: Mapping[str, Collection[str]] | None = None,
) -> list[str]:
    """Mark each ``call_guarded`` whose callee is an ``init_once`` read of an
    ``InitOnce(function)`` cell holding its target's object ``proven_target``
    (copy-on-write, as the global slot stamps are). A generic ``call_func``
    whose callee is such a read of a stateful function becomes the frame's
    ``alloc_task`` (``_task_constructor``), and one whose callee is a read of
    an ``InitOnce(intrinsic)`` cell with a proven call ABI becomes a direct
    intrinsic call. Return a diagnostic for each such call that keeps
    its guards or stays generic. A canonical from-import read also carries its
    function publication so TIR can bind live defaults on a captured call.

    A keyword call can also use a local creation as its captured operand.
    Admit that producer only with the namespace's code-rebinding premise.
    """
    if not plan.init_once and not plan.guarded_intrinsics and not namespaces:
        return []
    position, views = _init_once_views(functions, module_functions)
    from molt.cli.frontend_integration import on_demand_initialized_modules

    origins: dict[tuple[str, str], InitOnce | None] = {}
    on_demand = (
        on_demand_initialized_modules(dependencies) if dependencies else frozenset()
    )

    def origin(key: tuple[str, str]) -> InitOnce | None:
        """The InitOnce row a cell's object comes from: the cell's own row,
        or, through each completed canonical from-import (``from m import
        f``), the row of the cell it copies. Resolves only cells actually
        called, memoizing shared reexport tails."""
        path: set[tuple[str, str]] = set()
        result = None
        while key not in path:
            if key in origins:
                result = origins[key]
                break
            path.add(key)
            owner, name = key
            row = plan.init_once.get(owner, {}).get(name)
            if row is None:
                break
            result = row
            if initializers is None or namespaces is None or dependencies is None:
                break
            source = _imported_cell(
                owner, row, initializers, namespaces, dependencies, on_demand
            )
            if source is None:
                break
            key = source
        for visited in path:
            origins[visited] = result
        return result

    diagnostics: list[str] = []
    rewritten: dict[str, dict[str, Any]] = {}
    for module, current in views.items():
        for name, func in current.items():
            namespace = namespaces.get(module) if namespaces is not None else None
            premise = namespace.premise if namespace is not None else None
            can_bind_local_keyword = (
                premise is not None
                and not premise.code_rebinding
                and is_module_body_function(module, func)
                and may_contain_operations(func, {"call_keywords"})
                and may_contain_operations(func, {"func_new"})
            )
            # The remaining rewrites all need an initialized global read.
            # A generic call in an opaque body alone needs no editable IR.
            if not can_bind_local_keyword and (
                isinstance(published_facts(func), SourceModuleBodyFacts)
                or not may_contain_operations(func, {"module_get_global"})
            ):
                # Lowered source has only registry slots. A static-cell stamp
                # has already made a new, editable body at each affected site.
                continue
            ops = func.get("ops", ())
            reads = _init_once_reads(ops)
            changed: dict[int, list[dict[str, object]]] = {}
            local = (
                _local_keyword_producers(ops, func.get("params", ()))
                if can_bind_local_keyword
                else {}
            )
            names: set[str] | None = None

            def temporary(stem: str) -> str:
                nonlocal names
                if names is None:
                    names = set(func.get("params", ()))
                    for instr in ops:
                        names.update(instr.get("args") or ())
                        names.update(
                            instr[key] for key in ("out", "var") if key in instr
                        )
                candidate = f"__molt_{stem}_{index}"
                while candidate in names:
                    candidate += "_"
                names.add(candidate)
                return candidate

            for index, op in enumerate(ops):
                kind = op.get("kind")
                if kind == "module_get_global" and (read := reads.get(op.get("out"))):
                    fact = origin(read)
                    stored = plan.init_once.get(read[0], {}).get(read[1])
                    if (
                        fact is not None
                        and fact is not stored
                        and fact.value_kind == "function"
                    ):
                        producer = fact.producer
                        if (
                            producer is not None
                            and producer.get("kind") == "func_new"
                            and producer.get("task_kind") is None
                            and isinstance(target := producer.get("s_value"), str)
                            and target in position
                            and (signature := producer.get("python_signature"))
                            is not None
                            and "s_value" not in op
                        ):
                            changed[index] = [
                                {**op, "s_value": target, "python_signature": signature}
                            ]
                    continue
                if kind not in {"call_guarded", "call_func", "call_keywords"}:
                    continue
                args = op.get("args") or ()
                read = reads.get(args[0]) if args else None
                if read is None:
                    if (definition := local.get(index)) is not None:
                        producer = ops[definition]
                        target = producer.get("s_value")
                        signature = producer.get("python_signature")
                        if isinstance(target, str) and signature is not None:
                            capture = {**op, "s_value": target}
                            callee = (
                                functions[position[target]]
                                if target in position
                                else None
                            )
                            if _proven_call_reason(capture, producer, callee) is None:
                                changed[index] = [
                                    {
                                        **capture,
                                        "proven_target": True,
                                        "python_signature": signature,
                                    }
                                ]
                    continue
                cell_module, global_name = read
                fact = origin(read)
                abi = None
                if kind == "call_func":
                    if fact is not None:
                        abi = (
                            fact.intrinsic_abi
                            if fact.value_kind == "intrinsic"
                            else None
                        )
                    elif cell_module == module:
                        abi = plan.guarded_intrinsics.get(module, {}).get(global_name)
                if abi is not None:
                    direct = _intrinsic_call(op, abi)
                    if isinstance(direct, str):
                        diagnostics.append(
                            f"{module}:{op.get('source_line')} {global_name}(): "
                            f"generic intrinsic call: {direct}"
                        )
                    else:
                        changed[index] = (
                            _guarded_intrinsic_call(op, direct, temporary)
                            if fact is None
                            else [direct]
                        )
                    continue
                if fact is None or fact.value_kind != "function":
                    continue
                producer = fact.producer
                if fact.function not in position and fact.function not in current:
                    diagnostics.append(
                        f"{module}:{op.get('source_line')} {global_name}(): "
                        f"guarded call: {cell_module}'s store has no function record"
                    )
                    continue
                if kind == "call_func":
                    following = ops[index + 1] if index + 1 < len(ops) else {}
                    task = _task_constructor(
                        op,
                        producer,
                        position.__contains__,
                        following,
                        lambda: temporary("varargs"),
                    )
                    if isinstance(task, str):
                        diagnostics.append(
                            f"{module}:{op.get('source_line')} {global_name}(): "
                            f"generic task call: {task}"
                        )
                    elif task is not None:
                        changed[index] = task
                        acquisition = _checked_coroutine_await_alias(
                            ops, index, task[-1]
                        )
                        if acquisition is not None:
                            acquire_index, alias = acquisition
                            changed[acquire_index] = [alias]
                    continue
                target = str(op.get("s_value"))
                callee = functions[position[target]] if target in position else None
                reason = _proven_call_reason(op, producer, callee)
                if reason is not None:
                    form = "keyword" if kind == "call_keywords" else "guarded"
                    diagnostics.append(
                        f"{module}:{op.get('source_line')} {global_name}(): "
                        f"{form} call: {reason}"
                    )
                    continue
                proven = {**op, "proven_target": True}
                signature = (
                    producer.get("python_signature") if producer is not None else None
                )
                if kind == "call_keywords" and signature is not None:
                    # The callee's parameter shape travels with its proven
                    # identity, so TIR binds the call in any document (HF-670).
                    proven["python_signature"] = signature
                changed[index] = [proven]
            if changed:
                rewritten[name] = {
                    **func,
                    "ops": [
                        item
                        for index, op in enumerate(ops)
                        for item in changed.get(index, (op,))
                    ],
                }
    _write_back(functions, module_functions, position, rewritten)
    return diagnostics


# Constants whose copies no program can tell apart: an inline int, a bool,
# None and a float are immediate words, so a copy is the same object (``is``
# holds) with the same value. A big int, a string or a tuple is a heap object
# whose identity a copy would change; their reads keep the cell.
_IMMEDIATE_CONSTANTS = frozenset({"const", "const_bool", "const_none", "const_float"})


def propagate_init_once_values(
    functions: list[dict[str, Any]],
    module_functions: Mapping[str, list[dict[str, Any]]],
    plan: StaticCellPlan,
) -> int:
    """Carry the cell's unique publication to each init-dominated read.

    Immediate values can replace the read. A class keeps its real object
    identity and carries the definition as a value fact. Returns the number
    of reads updated."""
    if not plan.init_once:
        return 0
    position, views = _init_once_views(functions, module_functions)
    rewritten: dict[str, dict[str, Any]] = {}
    propagated = 0
    for current in views.values():
        for name, func in current.items():
            if isinstance(
                published_facts(func), SourceModuleBodyFacts
            ) or not may_contain_operations(func, {"module_get_global"}):
                continue
            ops = func.get("ops", ())
            reads = _init_once_reads(ops)
            if not reads:
                continue
            changed: dict[int, dict[str, Any]] = {}
            for index, op in enumerate(ops):
                read = (
                    reads.get(op.get("out"))
                    if op.get("kind") == "module_get_global"
                    else None
                )
                if read is None:
                    continue
                cell_module, global_name = read
                fact = plan.init_once.get(cell_module, {}).get(global_name)
                if fact is None:
                    continue
                if fact.class_definition is not None:
                    changed[index] = {**op, "class_definition": fact.class_definition}
                    continue
                if fact.value_kind != "other":
                    continue
                producer = fact.producer
                if producer is None or producer.get("kind") not in _IMMEDIATE_CONSTANTS:
                    continue
                constant = {
                    key: value
                    for key, value in producer.items()
                    if key in {"kind", "value", "f_value", "type_hint"}
                }
                source = {
                    key: value
                    for key, value in op.items()
                    if key in {"source_line", "col_offset", "end_col_offset"}
                }
                changed[index] = {**constant, **source, "out": op["out"]}
            if changed:
                propagated += len(changed)
                rewritten[name] = {
                    **func,
                    "ops": [changed.get(index, op) for index, op in enumerate(ops)],
                }
    _write_back(functions, module_functions, position, rewritten)
    return propagated


# Function cells (design 78, 5.9).


# The loads that hand a proven call its callee's function object: a method
# load on an exact receiver (5.7) and a static ``super()`` selection (5.10).
_METHOD_LOADS = frozenset({"load_method", "load_special_method", "load_super_method"})


@dataclass(frozen=True)
class FunctionCells:
    """Each cell-eligible module's function cells: the words after its layout
    that hold a proven callee's one function object, and the sites that store
    and read them. Sites are named by value, so op insertions keep them."""

    # module -> callee symbol -> word index in the module's cell block.
    cells: Mapping[str, Mapping[str, int]] = field(default_factory=dict)
    # function name -> `func_new` result -> (module, callee symbol).
    stores: Mapping[str, Mapping[str, tuple[str, str]]] = field(default_factory=dict)
    # function name -> proven `load_method` callable -> (module, callee symbol).
    reads: Mapping[str, Mapping[str, tuple[str, str]]] = field(default_factory=dict)
    # Why each other proven method load keeps `load_method`.
    diagnostics: tuple[str, ...] = ()

    # Eligible run-once makers. Only an actual exact TIR use requests storage.
    late_makers: Mapping[str, Mapping[str, str]] = field(default_factory=dict)

    def counts(self) -> dict[str, int]:
        return {module: len(rows) for module, rows in self.cells.items()}


def _proven_method_loads(
    execution: _ModuleExecution,
    initializer: ModuleInitializerFacts,
    diagnostics: list[str],
) -> Iterator[tuple[str, str, str, CallablePublication]]:
    """Yield proven loads dominated by their callee's sole run-once maker."""
    publications = initializer.callable_publications
    module = execution.module
    for func in execution.functions:
        name = func.get("name", "")
        # SourceOp has no program-proved method target until a binder rewrites it.
        if published_facts(func) is not None:
            continue
        ops = func.get("ops", ())
        loads = [
            (index, op)
            for index, op in enumerate(ops)
            if op.get("kind") in _METHOD_LOADS and op.get("proven_target")
        ]
        if not loads:
            continue
        # Each load selects the first strictly following proven call. Resolve
        # those uses and bound-pair escapes once, rather than scanning the
        # function again for every method load.
        used_values: set[str] = set()
        following_calls: dict[str, int] = {}
        consuming_calls: dict[int, int] = {}
        for index in range(len(ops) - 1, -1, -1):
            op = ops[index]
            args = op.get("args") or ()
            used_values.update(arg for arg in args if isinstance(arg, str))
            if (
                op.get("kind") in {"call_guarded", "call_keywords"}
                and op.get("proven_target")
                and args
                and isinstance(args[0], str)
            ):
                following_calls[args[0]] = index
            elif op.get("kind") in _METHOD_LOADS and op.get("proven_target"):
                callable_var = op.get("var")
                if isinstance(callable_var, str) and callable_var in following_calls:
                    consuming_calls[index] = following_calls[callable_var]
        for index, op in loads:
            callable_var = op.get("var")
            call_index = consuming_calls.get(index)
            call = ops[call_index] if call_index is not None else None
            symbol = call.get("s_value") if call is not None else None
            if not isinstance(callable_var, str) or not isinstance(symbol, str):
                continue
            pair = op.get("out")
            if pair in used_values:
                diagnostics.append(
                    f"{module}:{op.get('source_line')} {symbol}: method load kept: "
                    "its bound pair is read"
                )
                continue
            makers = publications.get(symbol, ())
            reason = None
            maker = None
            if len(makers) != 1:
                reason = f"{len(makers)} function makers make {symbol}"
            else:
                (maker,) = makers
                if not execution.chain.runs_once(maker.point):
                    reason = f"{symbol}'s func_new does not run once in {module}'s init"
            if reason is None and maker is not None:
                store = maker.point
                point = (name, index)
                chain = execution.chain
                if name in execution.body:
                    dominated = chain.dominates(store, point)
                else:
                    starts, _witness = execution.entries.get(name, (None, ""))
                    dominated = starts is not None and all(
                        chain.dominates(store, start) and (after or start != store)
                        for start, after in starts
                    )
                if not dominated:
                    reason = f"{name} may run before {symbol}'s func_new"
            if reason is not None or maker is None:
                diagnostics.append(
                    f"{module}:{op.get('source_line')} {symbol}: method load kept: {reason}"
                )
                continue
            yield name, callable_var, symbol, maker


def apply_function_cells(functions: list[dict[str, Any]], plan: FunctionCells) -> None:
    """Store each planned callee's object into its cell after its
    ``func_new``, and read it at each planned site in place of its method
    load. A rewritten function is a copy-on-write replacement."""
    if not plan.cells and not plan.late_makers:
        return
    for position, func in enumerate(functions):
        name = func.get("name", "")
        stores = plan.stores.get(name, {})
        reads = plan.reads.get(name, {})
        late_makers = plan.late_makers.get(name, {})
        if not stores and not reads and not late_makers:
            continue
        ops: list[dict[str, Any]] = []
        for op in func.get("ops", ()):
            callable_var = op.get("var")
            if (
                op.get("kind") in _METHOD_LOADS
                and op.get("proven_target")
                and callable_var in reads
            ):
                module, symbol = reads[callable_var]
                ops.append(
                    {
                        "kind": "static_cell_load",
                        "out": callable_var,
                        "global_slot": {
                            "module": module,
                            "index": plan.cells[module][symbol],
                            "cell": True,
                            "init_once": True,
                        },
                        **{k: op[k] for k in ("source_line",) if k in op},
                    }
                )
                continue
            made = op.get("out")
            if made in late_makers and op.get("kind") in FUNCTION_MAKERS:
                op = {**op, "exact_method": [*op["exact_method"], late_makers[made]]}
            ops.append(op)
            if op.get("kind") in FUNCTION_MAKERS and made in stores:
                module, symbol = stores[made]
                base = f"function_cells_base_{made}"
                ops.append({"kind": "static_cell_base", "s_value": module, "out": base})
                ops.append(
                    {
                        "kind": "static_cell_set",
                        "args": [base, made],
                        "global_slot": {
                            "module": module,
                            "index": plan.cells[module][symbol],
                            "cell": True,
                            "init_once": True,
                        },
                    }
                )
        functions[position] = {**func, "ops": ops}
