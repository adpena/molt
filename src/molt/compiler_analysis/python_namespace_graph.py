"""Shared namespace premises for closed Python source graphs (HF-226).

The syntax authority is ``python_namespace_writes``. This module projects those
summaries onto a caller-owned module topology; it never discovers modules or
reads source paths. Tooling discovery and fixed source inventories share this
aggregation, while each graph owner supplies package-child bindings and decides
when its premise has converged.
"""

from __future__ import annotations

from collections.abc import Callable, Iterable, Mapping
from dataclasses import dataclass, field, replace
from pathlib import Path
from types import MappingProxyType
from typing import TYPE_CHECKING, Final

if TYPE_CHECKING:
    from molt.backend_protocol_generated import InitializerShape


from molt.compiler_analysis.python_identity_catalog_generated import (
    MemberMask,
    NO_INVALID_MEMBERS,
)
from molt.compiler_analysis.python_binding_facts import ResolvedInitializer
from molt.compiler_analysis.python_binding_flow import (
    PythonBindingFlowPolicy,
    python_canonical_member_writes,
)
from molt.compiler_analysis.python_identity_catalog_generated import (
    IdentityWrite,
    IMPORT_SPEC_INITIALIZING,
    IMPORT_SPEC_ATTRIBUTES,
    PythonMember,
)
from molt.compiler_analysis.python_import_redirects import (
    NO_IMPORT_REDIRECTS,
    ImportRedirects,
    ImportWriter,
    import_redirects,
)
from molt.compiler_analysis.python_namespace_writes import (
    PythonNamePremises,
    PythonNamespaceWrite,
)
from molt.compiler_analysis.python_source_keys import PythonSourceKey
from molt.compiler_analysis.python_value_identity import (
    canonical_import_binding_write_mask,
)


# The frame-locals writer as a scan view states it: present, site elided.
_SCAN_FRAME_LOCALS_WRITER: Final = "a frame-locals writer in the graph"

# The premise fields a binding policy reads, each with the policy field it
# sets (``python_namespace_binding_policy``). A scan reads its premise only
# through this table and the ``__all__`` check's ``foreign_writes``, so a scan
# view keeps exactly these fields: its cache key holds nothing a scan does not
# read, and a field the policy does not read never re-keys a scan.
_BINDING_POLICY_FIELDS: Final = (
    ("normal_none_intrinsics", "normal_none_intrinsics"),
    ("foreign_writes", "foreign_namespace_writes"),
    ("foreign_universe", "foreign_namespace_universe"),
    ("member_writes", "callback_member_writes"),
    ("entry_member_writes", "entry_invalid_members"),
    ("noncanonical_imports", "noncanonical_imports"),
    ("opaque_activation_sources", "opaque_activation_sources"),
    ("code_rebinding", "code_rebinding"),
    ("frame_locals_writer", "frame_locals_writer"),
)


@dataclass(frozen=True, slots=True)
class PythonNamespacePremise:
    """One module's namespace premise, verified over a closed graph (HF-226).

    ``foreign_writes`` lists, sorted, the names graph code outside the module
    writes into its namespace: named writes and submodule bindings; ``None``
    when a written name is computed. ``member_writes`` lists the canonical
    members code anywhere in the graph writes. The binding flow keeps every
    other global and member fact across callbacks. ``namespace_reflected``
    holds when activated graph code may reach the module's namespace mapping
    by identity (a ``reflection`` row naming it or any module), so the mapping
    must hold every global. ``code_rebinding`` holds when activated graph code
    reads a code object (a ``code`` row) or a native extension can: then
    ``FunctionType`` may run any function over another globals mapping, so no
    function's global read is its module's. ``escape_writes`` pairs, sorted,
    each name some code stores as an attribute while the module's value has
    escaped (call_anatomy.md 4.5a) with its first writer site; those names are
    also in ``foreign_writes``.
    """

    foreign_writes: tuple[str, ...] | None
    member_writes: MemberMask
    entry_member_writes: MemberMask
    noncanonical_imports: tuple[str, ...]
    opaque_activation_sources: tuple[PythonSourceKey, ...] | None = None
    namespace_reflected: bool = False
    code_rebinding: bool = False
    escape_writes: tuple[tuple[str, str], ...] = ()
    # The first site that may assign ``__class__`` on an instance anywhere in
    # the graph: a named ``__class__`` store on a receiver that is not a
    # module, a computed-name attribute store, or a native extension. None:
    # no code can change an instance's class, so a constructor's result is
    # exactly its class for its whole lifetime (call_anatomy.md 4.5,
    # "Implementation (field slots)").
    instance_class_writer: str | None = None
    # The first site that may write a running function's locals through a
    # PEP 667 frame proxy: an ``f_locals`` use anywhere in the graph that may
    # write through it or hand it to code that may (a store, a delete, a
    # writing method, a return or an escape; a read is no writer), or a
    # native extension. None: no code can rebind a fast local behind its
    # function's back, so on a 3.13+ target a callback leaves a function's
    # locals in SSA as it does before 3.13 (HF-901).
    frame_locals_writer: str | None = None
    # Pairs (method source, class statement source), sorted: every entry of
    # the method binds its first parameter to an instance that class
    # statement built (`ReceiverFacts.exact_receivers`), so the method
    # compiles with an exact `self` (design 78, 3.8).
    exact_receivers: tuple[tuple[PythonSourceKey, PythonSourceKey], ...] = ()
    # Set only on a scan view: the names its source can spell. ``foreign_writes``
    # then lists only those, and the binding analysis treats any other name a
    # computed key reaches as foreign-written (HF-926).
    foreign_universe: frozenset[str] | None = None
    # The first site that may write a closure cell behind the code that owns
    # it: a named ``cell_contents`` store or delete anywhere in the graph, a
    # computed-name attribute store, a frame-locals writer (a PEP 667 proxy
    # writes free variables), or a native extension. None: a cell changes only
    # through a ``nonlocal`` or class-statement binding its own scope spells,
    # so a method's ``__class__`` cell holds its class once the class statement
    # creates it (design 78, 5.10 step 4: static ``super()``).
    cell_writer: str | None = None
    normal_none_intrinsics: int = 0
    # Rows (initializer source, class statement source, construction sites),
    # sorted: only resolved constructions enter the class's initializer
    # (`ReceiverFacts.resolved_initializers`, the generalization of
    # ``exact_receivers``), so no unseen caller runs its generic body once
    # each site enters it directly.
    resolved_initializers: tuple[ResolvedInitializer, ...] = ()
    # Pairs (class statement source, reason), sorted: the first entry or
    # exposure that refused each constructed class statement its row.
    initializer_refusals: tuple[tuple[PythonSourceKey, str], ...] = ()
    # The first site that writes a computed name into this namespace when
    # ``foreign_writes`` is None; diagnostics name it.
    foreign_writer: str | None = None

    def scan_view(
        self, universe: frozenset[str] | None = None
    ) -> PythonNamespacePremise:
        """The premise a source scan reads, for a source naming ``universe``.

        A scan reads the premise only through its binding policy
        (``python_namespace_binding_policy``, not lowering) and the ``__all__``
        export check, so the view keeps the ``_BINDING_POLICY_FIELDS`` and
        every other field takes its default. Lowering-only facts
        (``exact_receivers``, escape writer sites, namespace reflection, the
        instance-class and cell writers) therefore never revise or re-key
        a scan. With ``universe`` (the module's syntax facts, ``SyntaxFactsTable``) the
        foreign names shrink to those the source can spell: the binding
        analysis reaches any other name only through a computed key, and then
        treats it as foreign-written. A write of a name the module never spells
        therefore neither revises nor re-keys its scan (HF-926).
        """
        if self.foreign_universe is not None:
            raise ValueError("a scan view is not a whole premise")
        foreign = self.foreign_writes
        if foreign is None or universe is None:
            universe = None
        else:
            foreign = tuple(name for name in foreign if name in universe)
        read = {name: getattr(self, name) for name, _policy in _BINDING_POLICY_FIELDS}
        read.update(
            foreign_writes=foreign,
            foreign_universe=universe,
            # A scan reads only whether a frame-locals writer exists, never
            # its site, so a site change re-keys no scan.
            frame_locals_writer=None
            if self.frame_locals_writer is None
            else _SCAN_FRAME_LOCALS_WRITER,
        )
        return PythonNamespacePremise(**read)

    def escape_writer(self, name: str) -> str | None:
        """The first site that may write ``name`` through an escaped value."""
        return dict(self.escape_writes).get(name)


def _first_writer(premise: PythonNamespacePremise | None) -> str:
    if premise is None or premise.foreign_writer is None:
        return ""
    return f" (first at {premise.foreign_writer})"


def python_namespace_stability_reason(
    own_names: frozenset[str] | None, premise: PythonNamespacePremise | None, name: str
) -> str | None:
    """Why code may rebind ``name`` after initialization, or None."""
    if own_names is None:
        return "its module can write an unknown global"
    if name in own_names:
        return "deferred code in its module writes it (global declaration)"
    if premise is None or premise.foreign_writes is None:
        return (
            "the program writes some module namespace by a computed name "
            "or mapping, so no module's foreign writers are known"
            + _first_writer(premise)
        )
    writer = premise.escape_writer(name)
    if writer is not None:
        return f"written at {writer} through an escaped module value"
    if name in premise.foreign_writes:
        return "another module writes it by name"
    return None


@dataclass(frozen=True, slots=True)
class SourceModulePublications:
    leading_imports: Mapping[str, str]
    functions: Mapping[str, PythonSourceKey]
    qualified_calls: Mapping[PythonSourceKey, tuple[str, str]]
    module_getattr: bool


@dataclass(frozen=True, slots=True)
class SourceModuleNames:
    """A module's namespace declarations, computed from its source by the
    Rust producer (``molt.cli.syntax_facts``, ``molt-discovery``):

    ``universe`` every name its own code can reach in its namespace by
    spelling (module symbols, nested scopes' global symbols, string-literal
    identifiers, annotation names and the implicit module dunders); a name
    outside it reaches the namespace only through a computed key, which the
    binding analysis treats as foreign-written under a scan view.
    ``initializer_bindings`` the module symbols that are assigned, imported
    or define a namespace; ``isolate_spawn_line`` the first line whose string
    literal names ``molt_thread_spawn``; ``callable_candidates`` its
    undecorated top-level defs whose bodies only bind plainly.
    """

    universe: frozenset[str]
    initializer_bindings: frozenset[str]
    isolate_spawn_line: int | None
    callable_candidates: tuple[tuple[PythonSourceKey, str], ...]
    has_star_import: bool
    needs_body_publication: bool
    initializer: InitializerShape
    publications: SourceModulePublications


def python_namespace_binding_policy[P: PythonBindingFlowPolicy](
    policy: P, premise: PythonNamespacePremise | None
) -> P:
    """Apply a closed graph's initial and future uncertainty together.

    A reached writer may already have run before the first acquisition. Its
    entry mask must travel with callback writes through every graph consumer.
    Standalone callers keep their explicit policy when no graph was proved.

    Exposure lets unknown code activate a definition. A code rebinder permits
    that activation to read another globals mapping. Discovery and lowering
    consume these independent facts from the same graph premise.
    """
    if premise is None:
        return policy
    values = {
        policy_field: getattr(premise, premise_field)
        for premise_field, policy_field in _BINDING_POLICY_FIELDS
    }
    return replace(policy, **values)


@dataclass(frozen=True, slots=True)
class PythonGraphNamespaceWrites:
    """Named namespace writes found in one walk of a closed graph."""

    # Target source -> names written into it; None when a name is computed.
    by_source: Mapping[Path, frozenset[str] | None]
    # Names written into a namespace reached by a computed ``sys.modules`` key.
    any_module: frozenset[str] | None
    members: MemberMask
    entry_members: MemberMask
    # Sources whose namespace mapping a reflection row reaches; None when one
    # reaches any module's (a computed key, ``__globals__``, ``f_globals``).
    reflected: frozenset[Path] | None = frozenset()
    # Whether some activated code reads a code object (a ``code`` row).
    code_rebinding: bool = False
    # Named attribute stores on receivers that are not module references,
    # each with its first writer site (``member_store`` rows).
    member_stores: Mapping[str, str] = field(default_factory=dict)
    # Sources whose module value escapes; None when a computed key's does.
    escaped: frozenset[Path] | None = frozenset()
    # First computed writer for each identity-sensitive member it may spell.
    computed_member_writes: Mapping[str, str] = field(default_factory=dict)
    # Who can change what an import yields (bedrock §13, D1): one graph fact.
    import_redirects: ImportRedirects = NO_IMPORT_REDIRECTS
    # The first ``frame_locals`` row's site (a PEP 667 frame proxy use that
    # may write).
    frame_locals_writer: str | None = None
    # Named attribute stores on a local proven to hold a function or class
    # object (``local_definition_store`` rows): module writes only while a
    # frame-locals writer could rebind that local (``_escape_writes``).
    local_definition_stores: Mapping[str, str] = field(default_factory=dict)
    # Rows named from a finite string set whose premises held in this walk,
    # each group with its computed-name projection (HF-1306). A graph that
    # fails a group's premise joins the projection (``_set_premise_fails``).
    conditional: tuple[ConditionalWrites, ...] = ()

    def premise(
        self,
        source: Path,
        children: frozenset[str],
        *,
        noncanonical_imports: tuple[str, ...] = (),
        opaque_activation_sources: tuple[PythonSourceKey, ...] | None = None,
        native_code: bool = False,
    ) -> PythonNamespacePremise:
        if native_code and any(group.premises.local for group in self.conditional):
            # Native code writes frame locals, which voids these groups; this
            # walk held them as named. No caller walks a native graph here.
            raise ValueError(
                "a native graph voids set-named rows: walk it with its "
                "frame-locals writer"
            )
        frame_locals_writer = _frame_locals_writer(
            self.frame_locals_writer, native_code
        )
        return _namespace_premise(
            self.by_source.get(source, frozenset()),
            self.any_module,
            self.members,
            self.entry_members,
            children,
            _redirected_canonical(
                noncanonical_imports, self.import_redirects.canonical_redirected()
            ),
            opaque_activation_sources,
            self.reflected is None or source in self.reflected,
            self.code_rebinding or native_code,
            _escape_writes(
                self.member_stores,
                self.local_definition_stores,
                frame_locals_writer is not None,
            )
            if self.escaped is None or source in self.escaped
            else _NO_ESCAPE_WRITES,
            _instance_class_writer(
                self.member_stores, self.computed_member_writes, native_code
            ),
            frame_locals_writer,
            _cell_writer(
                self.member_stores,
                self.computed_member_writes,
                self.frame_locals_writer,
                native_code,
            ),
        )


def _redirected_canonical(
    noncanonical_imports: tuple[str, ...], redirected: tuple[str, ...]
) -> tuple[str, ...]:
    """A canonical provider some writer redirects is not canonical (M7)."""
    if not redirected:
        return noncanonical_imports
    return tuple(sorted({*noncanonical_imports, *redirected}))


def _instance_class_writer(
    stores: Mapping[str, str], computed: Mapping[str, str], native_code: bool
) -> str | None:
    if IdentityWrite.INSTANCE_CLASS in stores:
        return stores[IdentityWrite.INSTANCE_CLASS]
    site = computed.get(IdentityWrite.INSTANCE_CLASS)
    return site or ("a native extension module" if native_code else None)


def _cell_writer(
    stores: Mapping[str, str],
    computed: Mapping[str, str],
    frame_locals: str | None,
    native_code: bool,
) -> str | None:
    for site in (
        stores.get(IdentityWrite.CELL_CONTENTS),
        computed.get(IdentityWrite.CELL_CONTENTS),
        frame_locals,
    ):
        if site is not None:
            return site
    return "a native extension module" if native_code else None


def _frame_locals_writer(site: str | None, native_code: bool) -> str | None:
    if site is not None:
        return site
    return "a native extension module" if native_code else None


def _site_order(site: str) -> tuple[str, int]:
    label, _, line = site.rpartition(":")
    return (label, int(line)) if line.isdigit() else (site, 0)


def _earlier_site(known: str | None, site: str | None) -> bool:
    """Whether ``site`` is a first writer site to keep over ``known``."""
    return site is not None and (
        known is None or _site_order(site) < _site_order(known)
    )


@dataclass(frozen=True, slots=True)
class _EscapeWrites:
    rows: tuple[tuple[str, str], ...]
    names: frozenset[str]


_NO_ESCAPE_WRITES = _EscapeWrites((), frozenset())


def _escape_writes(
    stores: Mapping[str, str],
    local_definitions: Mapping[str, str],
    frame_locals_can_rebind: bool,
) -> _EscapeWrites:
    """Project stores to escaped modules, including locals a frame writer can rebind."""
    if frame_locals_can_rebind and local_definitions:
        stores = {**local_definitions, **stores}
    if not stores:
        return _NO_ESCAPE_WRITES
    return _EscapeWrites(tuple(sorted(stores.items())), frozenset(stores))


@dataclass(frozen=True, slots=True)
class ConditionalWrites:
    """Rows named from one finite string set, under the set's premises."""

    premises: PythonNamePremises
    # The same rows with their names computed: what they write when a premise
    # fails.
    widened: PythonGraphNamespaceWrites


def _set_premise_fails(
    premises: PythonNamePremises,
    frame_locals_writer: str | None,
    members: MemberMask,
    by_source: Mapping[Path, frozenset[str] | set[str] | None],
    any_module: frozenset[str] | set[str] | None,
) -> bool:
    """Whether a graph voids a finite string set's premises.

    A set that reads a local holds only while no frame-locals writer exists
    (the predicate ``_escape_writes`` reads). A builtin the set calls holds
    only while no write reaches it: neither ``builtins`` nor any module
    namespace, which could shadow it, may receive that name.
    """
    if premises.local and frame_locals_writer is not None:
        return True
    for name in premises.builtins:
        if members & python_canonical_member_writes("builtins", name):
            return True
        if any_module is None or name in any_module:
            return True
        if any(names is None or name in names for names in by_source.values()):
            return True
    return False


def _computed_name(write: PythonNamespaceWrite) -> PythonNamespaceWrite:
    """A set-named row with its name computed: its premise-failure meaning."""
    if write.construct in {"member_store", "local_definition_store"}:
        return replace(
            write, name=None, construct="computed_member_store", name_premises=None
        )
    return replace(write, name=None, name_premises=None)


NO_GRAPH_NAMESPACE_WRITES = PythonGraphNamespaceWrites(
    MappingProxyType({}), frozenset(), NO_INVALID_MEMBERS, NO_INVALID_MEMBERS
)


def _namespace_premise(
    named: frozenset[str] | set[str] | None,
    any_module: frozenset[str] | set[str] | None,
    members: MemberMask,
    entry_members: MemberMask,
    children: frozenset[str],
    noncanonical_imports: tuple[str, ...],
    opaque_activation_sources: tuple[PythonSourceKey, ...] | None,
    reflected: bool = False,
    code_rebinding: bool = False,
    escape_writes: _EscapeWrites = _NO_ESCAPE_WRITES,
    instance_class_writer: str | None = None,
    frame_locals_writer: str | None = None,
    cell_writer: str | None = None,
    normal_none_intrinsics: int = 0,
) -> PythonNamespacePremise:
    return PythonNamespacePremise(
        None
        if named is None or any_module is None
        else tuple(sorted(children | named | any_module | escape_writes.names)),
        members,
        entry_members,
        noncanonical_imports,
        opaque_activation_sources,
        reflected,
        code_rebinding,
        escape_writes.rows,
        instance_class_writer,
        frame_locals_writer,
        cell_writer=cell_writer,
        normal_none_intrinsics=normal_none_intrinsics,
    )


def bind_namespace_writer(
    write: PythonNamespaceWrite, module: str
) -> PythonNamespaceWrite:
    """Name the writing module of an own-module escape for a flattened graph walk.

    An ``own_module_escape`` row means the writer's own module value escaped;
    a caller that aggregates many modules' rows at once names it here.
    """
    if write.construct != "own_module_escape":
        return write
    return replace(write, module=module, construct="module_escape")


def _import_writer(
    write: PythonNamespaceWrite, label: str, construct: str
) -> ImportWriter:
    site = f"{label}:{write.line}"
    source = write.source_site
    if (
        label != "<module>"
        and source is not None
        and source[0] == write.line
        and write.line > 0
    ):
        return ImportWriter(site, construct, (source,), unanchored=False)
    return ImportWriter(site, construct)


def graph_python_namespace_writes(
    writes: Iterable[PythonNamespaceWrite],
    resolve_module: Callable[[str], Path | None],
    *,
    entry: bool = True,
    writer: tuple[str, Path] | None = None,
) -> PythonGraphNamespaceWrites:
    """Aggregate named writes against the caller's admitted source topology.

    Source capture, package children, graph discovery and fixpoint scheduling
    remain with the graph owner; this function performs no filesystem work.
    Rows named from a finite string set join by name while this walk keeps
    their premises; a group the walk voids joins computed (HF-1306).
    """
    rows = tuple(writes)
    groups: dict[PythonNamePremises, list[PythonNamespaceWrite]] = {}
    for write in rows:
        if write.name_premises is not None:
            groups.setdefault(write.name_premises, []).append(write)
    if not groups:
        return _graph_rows(rows, resolve_module, entry=entry, writer=writer)
    failed: set[PythonNamePremises] = set()
    while True:
        graph = _graph_rows(
            (
                *rows,
                *(
                    _computed_name(row)
                    for premises in failed
                    for row in groups[premises]
                ),
            ),
            resolve_module,
            entry=entry,
            writer=writer,
        )
        voided = {
            premises
            for premises in groups
            if premises not in failed
            and _set_premise_fails(
                premises,
                graph.frame_locals_writer,
                graph.members,
                graph.by_source,
                graph.any_module,
            )
        }
        if not voided:
            break
        failed |= voided
    return replace(
        graph,
        conditional=tuple(
            ConditionalWrites(
                premises,
                _graph_rows(
                    tuple(_computed_name(row) for row in groups[premises]),
                    resolve_module,
                    entry=entry,
                    writer=writer,
                ),
            )
            for premises in sorted(groups)
            if premises not in failed
        ),
    )


def _graph_rows(
    writes: Iterable[PythonNamespaceWrite],
    resolve_module: Callable[[str], Path | None],
    *,
    entry: bool,
    writer: tuple[str, Path] | None,
) -> PythonGraphNamespaceWrites:
    """One walk of rows whose names are taken as written."""
    by_source: dict[Path, set[str] | None] = {}
    any_module: set[str] | None = set()
    reflected: set[Path] | None = set()
    code_rebinding = False
    members = NO_INVALID_MEMBERS
    member_stores: dict[str, str] = {}
    local_definition_stores: dict[str, str] = {}
    computed_member_writes: dict[str, str] = {}
    frame_locals: tuple[int, str] | None = None
    escaped: set[Path] | None = set()
    label = writer[0] if writer is not None else "<module>"
    global_writers: list[ImportWriter] = []
    key_writers: list[tuple[str, ImportWriter]] = []
    bound_writers = []
    guarded = []
    # D2b spec facts (python_import_redirects.ImportRedirects.closed_writers).
    spec_writers: list[tuple[str | None, ImportWriter]] = []
    spec_member_stores: list[ImportWriter] = []
    escaped_names: set[str] | None = set()
    import_hook_writers: list[ImportWriter] = []
    for write in writes:
        site = f"{label}:{write.line}"
        if write.construct in {"attribute", "setattr", "namespace"} and (
            write.name is None or write.name in IMPORT_SPEC_ATTRIBUTES
        ):
            spec_writers.append(
                (
                    write.module,
                    _import_writer(
                        write,
                        label,
                        f"{write.construct} store of {write.name or 'a name'}",
                    ),
                )
            )
        elif (
            write.construct == "member_store" and write.name == IMPORT_SPEC_INITIALIZING
        ):
            spec_writers.append(
                (None, _import_writer(write, label, "an _initializing store"))
            )
        elif write.construct == "member_store" and write.name in IMPORT_SPEC_ATTRIBUTES:
            # Joined with escaped module values as the premise joins named
            # stores (``_escape_writes``); a computed store on a non-module
            # receiver writes no module namespace there either.
            spec_member_stores.append(
                _import_writer(write, label, f"a store of {write.name}")
            )
        if write.construct == "module_escape" and escaped_names is not None:
            if write.module is None:
                escaped_names = None
            else:
                escaped_names.add(write.module)
        elif write.construct == "own_module_escape" and escaped_names is not None:
            if writer is None:
                escaped_names = None
            else:
                escaped_names.add(writer[0])
        if write.construct == "guarded_import":
            guarded.append(
                (
                    write.module if write.key_bound is None else write.key_bound,
                    _import_writer(
                        write, label, "an import under a swallowing handler"
                    ),
                    write.initialized,
                )
            )
            continue
        if write.construct == "frame_locals":
            if frame_locals is None or write.line < frame_locals[0]:
                frame_locals = (write.line, f"{label}:{write.line}")
            continue
        if write.construct == "computed_member_store":
            for name in IdentityWrite:
                if (
                    write.key_bound is None or write.key_bound.admits(name)
                ) and _earlier_site(computed_member_writes.get(name), site):
                    computed_member_writes[name] = site
            continue
        if write.construct == "member_store":
            assert write.name is not None
            member_stores.setdefault(write.name, f"{label}:{write.line}")
            continue
        if write.construct == "local_definition_store":
            assert write.name is not None
            local_definition_stores.setdefault(write.name, f"{label}:{write.line}")
            continue
        if write.construct in {"module_escape", "own_module_escape"}:
            if escaped is None:
                continue
            spelling = write.module
            if write.construct == "own_module_escape":
                # Without its writer's source the value is any module's.
                if writer is None:
                    escaped = None
                else:
                    escaped.add(writer[1])
            elif spelling is None:
                escaped = None
            elif (target := resolve_module(spelling)) is not None:
                escaped.add(target)
            continue
        if write.construct == "code":
            code_rebinding = True
            continue
        if write.construct == "reflection":
            if write.module is None:
                reflected = None
            elif reflected is not None:
                target = resolve_module(write.module)
                if target is not None:
                    reflected.add(target)
            continue
        if write.construct == "import_binding":
            key = write.name if write.key_bound is None else write.key_bound
            members |= canonical_import_binding_write_mask(key)
            if write.name is not None:
                key_writers.append(
                    (
                        write.name,
                        _import_writer(
                            write, label, f"sys.modules[{write.name!r}] write"
                        ),
                    )
                )
            elif write.key_bound is not None:
                bound = write.key_bound
                bound_writers.append(
                    (
                        bound,
                        _import_writer(
                            write,
                            label,
                            f"sys.modules write of a key {bound.prefix!r}...{bound.suffix!r}",
                        ),
                    )
                )
            else:
                global_writers.append(
                    _import_writer(
                        write, label, "sys.modules write of an unbounded key"
                    )
                )
            continue
        written = python_canonical_member_writes(write.module, write.name)
        members |= written
        if written & int(
            PythonMember.SYS_MODULES
            | PythonMember.IMPORT_HOOKS
            | PythonMember.BUILTINS_IMPORT
        ):
            member_writer = _import_writer(
                write, label, f"write of {write.module}.{write.name}"
            )
            global_writers.append(member_writer)
            if written & int(PythonMember.BUILTINS_IMPORT):
                import_hook_writers.append(member_writer)
        if write.module is None:
            if write.name is None or any_module is None:
                any_module = None
            else:
                any_module.add(write.name)
            continue
        target = resolve_module(write.module)
        if target is None:
            # Not a local module: an attribute of some object, or a module
            # outside this graph's sources.
            continue
        names = by_source.setdefault(target, set())
        if write.name is None or names is None:
            by_source[target] = None
        else:
            names.add(write.name)
    return PythonGraphNamespaceWrites(
        MappingProxyType(
            {
                source: None if names is None else frozenset(names)
                for source, names in by_source.items()
            }
        ),
        None if any_module is None else frozenset(any_module),
        members,
        members if entry else NO_INVALID_MEMBERS,
        None if reflected is None else frozenset(reflected),
        code_rebinding,
        MappingProxyType(member_stores),
        None if escaped is None else frozenset(escaped),
        MappingProxyType(computed_member_writes),
        import_redirects(
            global_writers,
            key_writers,
            bound_writers,
            guarded,
            spec_writers,
            spec_member_stores,
            escaped_names,
            import_hook_writers,
        ),
        None if frame_locals is None else frame_locals[1],
        MappingProxyType(local_definition_stores),
    )
